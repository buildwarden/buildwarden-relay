//! The Hyper-V variant's boot disk, written and read back here, byte by
//! byte, so that the same UKI gives the same disk: no tool's time, serial
//! number or random identifier enters it (minimal-vm-hyperv, decision 9).
//!
//! - the UKI: the systemd stub with sections added, as systemd's `ukify`
//!   adds them (the PE/COFF format);
//! - one FAT32 file system holding `\EFI\BOOT\BOOTX64.EFI` alone, of
//!   [`ESP_MIB`] MiB (Microsoft's FAT specification);
//! - a GPT disk with that one EFI system partition (UEFI 2.10, 5.3);
//! - that disk as a fixed VHDX (MS-VHDX 1.0), which a generation 2 VM boots.
//!
//! Every identifier these formats carry is derived from a seed the caller
//! gives, the UKI's sha256: the same UKI, the same disk. Each reader takes
//! what a writer here wrote and refuses anything else by name.

use crate::Result;

/// The EFI system partition's size, as the hyperv driver's disk has it.
pub const ESP_MIB: u64 = 64;

const MIB: usize = 1024 * 1024;
const SECTOR: usize = 512;

// ---------------------------------------------------------------- PE/COFF

/// A PE section added to the stub: its name and its bytes.
pub type Section<'a> = (&'a str, &'a [u8]);

fn u16_at(b: &[u8], at: usize) -> Result<u16> {
    b.get(at..at + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .ok_or_else(|| format!("the file ends before byte {at}"))
}

fn u32_at(b: &[u8], at: usize) -> Result<u32> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| format!("the file ends before byte {at}"))
}

fn u64_at(b: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from(u32_at(b, at)?) | (u64::from(u32_at(b, at + 4)?) << 32))
}

fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

fn align(v: usize, to: usize) -> usize {
    v.div_ceil(to) * to
}

fn usize_of(v: u32) -> usize {
    usize::try_from(v).unwrap_or(usize::MAX)
}

fn u32_of(v: usize) -> Result<u32> {
    u32::try_from(v).map_err(|_| format!("{v} does not fit the format's 32 bits"))
}

/// Where a PE32+ image's headers are: the COFF header, the optional
/// header, and the section table.
struct Pe {
    coff: usize,
    optional: usize,
    table: usize,
    count: usize,
}

fn pe(image: &[u8]) -> Result<Pe> {
    if image.get(0..2) != Some(b"MZ") {
        return Err("it is no PE image: no MZ".into());
    }
    let sig = usize_of(u32_at(image, 0x3c)?);
    if image.get(sig..sig + 4) != Some(b"PE\0\0") {
        return Err("it is no PE image: no PE signature".into());
    }
    let coff = sig + 4;
    let optional = coff + 20;
    if u16_at(image, optional)? != 0x20b {
        return Err("it is no PE32+ image".into());
    }
    let table = optional + usize::from(u16_at(image, coff + 16)?);
    Ok(Pe {
        coff,
        optional,
        table,
        count: usize::from(u16_at(image, coff + 2)?),
    })
}

/// The stub with `sections` added after its own, in their order, each
/// initialized, read-only data, as `ukify` adds them: at the next free
/// address of the image's alignment and the end of the file.
pub fn add_sections(stub: &[u8], sections: &[Section]) -> Result<Vec<u8>> {
    let p = pe(stub).map_err(|e| format!("the stub: {e}"))?;
    let o = p.optional;
    let (section_align, file_align) = (
        usize_of(u32_at(stub, o + 32)?),
        usize_of(u32_at(stub, o + 36)?),
    );
    let headers = usize_of(u32_at(stub, o + 60)?);
    let mut out = stub.to_vec();
    let mut end = 0;
    for i in 0..p.count {
        let at = p.table + 40 * i;
        let (size, address) = (
            usize_of(u32_at(stub, at + 8)?),
            usize_of(u32_at(stub, at + 12)?),
        );
        end = end.max(address + size);
        // A section's data inside the headers would be overwritten by the
        // new section headers.
        let raw = usize_of(u32_at(stub, at + 20)?);
        if raw != 0 && raw < p.table + 40 * (p.count + sections.len()) {
            return Err("the stub has no room for more section headers".into());
        }
    }
    if p.table + 40 * (p.count + sections.len()) > headers {
        return Err("the stub has no room for more section headers".into());
    }
    let mut initialized = u32_at(stub, o + 8)?;
    for (i, (name, data)) in sections.iter().enumerate() {
        if name.len() > 8 {
            return Err(format!("the section name {name} is longer than 8 bytes"));
        }
        out.resize(align(out.len(), file_align), 0);
        let (raw, address) = (out.len(), align(end, section_align));
        out.extend_from_slice(data);
        out.resize(align(out.len(), file_align), 0);
        let raw_size = align(data.len(), file_align);
        let at = p.table + 40 * (p.count + i);
        out[at..at + 40].fill(0);
        out[at..at + name.len()].copy_from_slice(name.as_bytes());
        put32(&mut out, at + 8, u32_of(data.len())?);
        put32(&mut out, at + 12, u32_of(address)?);
        put32(&mut out, at + 16, u32_of(raw_size)?);
        put32(&mut out, at + 20, u32_of(raw)?);
        // IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_MEM_READ
        put32(&mut out, at + 36, 0x4000_0040);
        end = address + data.len();
        initialized = initialized.wrapping_add(u32_of(raw_size)?);
    }
    put16(
        &mut out,
        p.coff + 2,
        u16::try_from(p.count + sections.len()).map_err(|_| "too many sections")?,
    );
    put32(&mut out, o + 8, initialized);
    put32(&mut out, o + 56, u32_of(align(end, section_align))?);
    // The checksum stays the stub's, 0: UEFI does not check it.
    Ok(out)
}

/// A PE image's sections: each one's name and its bytes, as long as its
/// virtual size.
pub fn sections(image: &[u8]) -> Result<Vec<(String, Vec<u8>)>> {
    let p = pe(image)?;
    (0..p.count)
        .map(|i| {
            let at = p.table + 40 * i;
            let name = image
                .get(at..at + 8)
                .ok_or("the section table is cut short")?;
            let name: String = name
                .iter()
                .take_while(|b| **b != 0)
                .map(|b| char::from(*b))
                .collect();
            let size = usize_of(u32_at(image, at + 8)?).min(usize_of(u32_at(image, at + 16)?));
            let raw = usize_of(u32_at(image, at + 20)?);
            let data = image
                .get(raw..raw + size)
                .ok_or_else(|| format!("the section {name} lies outside the file"))?;
            Ok((name, data.to_vec()))
        })
        .collect()
}

// ---------------------------------------------------------- identifiers

/// A GUID derived from `seed` and what it is for, in the mixed-endian
/// form both GPT and VHDX store; version 8 (RFC 9562: neither random nor
/// of a time), since it is a function of the UKI.
fn derived_guid(seed: &[u8], purpose: &str) -> [u8; 16] {
    // FNV-1a, two lanes: identifiers, not security.
    let lane = |basis: u64| {
        seed.iter().chain(purpose.as_bytes()).fold(basis, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
        })
    };
    let mut g = [0; 16];
    g[..8].copy_from_slice(&lane(0xcbf2_9ce4_8422_2325).to_le_bytes());
    g[8..].copy_from_slice(&lane(0x6c62_272e_07bb_0142).to_le_bytes());
    g[7] = (g[7] & 0x0f) | 0x80;
    g[8] = (g[8] & 0x3f) | 0x80;
    g
}

/// A GUID of its text form, in the mixed-endian form GPT and VHDX store.
fn guid(text: &str) -> [u8; 16] {
    let hex: Vec<u8> = text
        .bytes()
        .filter(u8::is_ascii_hexdigit)
        .collect::<Vec<_>>()
        .chunks(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap_or("00"), 16).unwrap_or(0))
        .collect();
    let mut g = [0; 16];
    if hex.len() == 16 {
        g.copy_from_slice(&hex);
        g[0..4].reverse();
        g[4..6].reverse();
        g[6..8].reverse();
    }
    g
}

/// CRC-32 (IEEE 802.3, reflected), which GPT's headers carry.
fn crc32(data: &[u8]) -> u32 {
    crc(data, 0xedb8_8320)
}

/// CRC-32C (Castagnoli, reflected), which VHDX's headers carry.
fn crc32c(data: &[u8]) -> u32 {
    crc(data, 0x82f6_3b78)
}

fn crc(data: &[u8], poly: u32) -> u32 {
    let mut table = [0u32; 256];
    for (i, t) in (0u32..).zip(table.iter_mut()) {
        *t = (0..8).fold(i, |c, _| if c & 1 == 1 { poly ^ (c >> 1) } else { c >> 1 });
    }
    !data.iter().fold(!0u32, |c, b| {
        table[usize::from(c.to_le_bytes()[0] ^ *b)] ^ (c >> 8)
    })
}

// ------------------------------------------------------------------ FAT32

/// The FAT32 file system's geometry: 512-byte sectors and clusters, 32
/// reserved sectors, two FATs.
const RESERVED: usize = 32;

fn fat_sectors(total: usize) -> usize {
    let mut fat = 1;
    loop {
        let clusters = total - RESERVED - 2 * fat;
        let need = ((clusters + 2) * 4).div_ceil(SECTOR);
        if need <= fat {
            return fat;
        }
        fat = need;
    }
}

/// One directory entry: an 8.3 name of 11 bytes, its attribute, its first
/// cluster and size, at 1980-01-01 00:00, FAT's first instant.
fn entry(name: &[u8; 11], attr: u8, cluster: u32, size: u32) -> [u8; 32] {
    let mut e = [0u8; 32];
    e[..11].copy_from_slice(name);
    e[11] = attr;
    for at in [16, 18, 24] {
        put16(&mut e, at, 0x0021);
    }
    // Its high half, then its low half.
    e[20..22].copy_from_slice(&cluster.to_le_bytes()[2..]);
    e[26..28].copy_from_slice(&cluster.to_le_bytes()[..2]);
    put32(&mut e, 28, size);
    e
}

const DIRECTORY: u8 = 0x10;
const ARCHIVE: u8 = 0x20;
const EOC: u32 = 0x0fff_ffff;

/// A FAT32 file system of `ESP_MIB` MiB, `hidden` sectors into its disk,
/// holding `\EFI\BOOT\BOOTX64.EFI` = `file` alone.
fn fat32(file: &[u8], hidden: u32, volume_id: u32) -> Result<Vec<u8>> {
    let total = usize::try_from(ESP_MIB).unwrap_or_default() * MIB / SECTOR;
    let fat = fat_sectors(total);
    let clusters = total - RESERVED - 2 * fat;
    let file_clusters = file.len().div_ceil(SECTOR);
    // Clusters 2, 3 and 4: the root, EFI and EFI\BOOT; then the file's.
    let used = 3 + file_clusters;
    if used > clusters {
        return Err(format!(
            "BOOTX64.EFI has {} bytes, more than the {ESP_MIB} MiB system partition holds",
            file.len()
        ));
    }
    let mut fs = vec![0u8; total * SECTOR];
    let boot = &mut fs[..SECTOR];
    boot[..3].copy_from_slice(&[0xeb, 0x58, 0x90]);
    boot[3..11].copy_from_slice(b"BWRELAY ");
    put16(boot, 11, 512);
    boot[13] = 1;
    put16(boot, 14, u16::try_from(RESERVED).unwrap_or_default());
    boot[16] = 2;
    boot[21] = 0xf8;
    put16(boot, 24, 32);
    put16(boot, 26, 64);
    put32(boot, 28, hidden);
    put32(boot, 32, u32_of(total)?);
    put32(boot, 36, u32_of(fat)?);
    put32(boot, 44, 2);
    put16(boot, 48, 1);
    put16(boot, 50, 6);
    boot[64] = 0x80;
    boot[66] = 0x29;
    put32(boot, 67, volume_id);
    // No label: a label here wants its twin entry in the root, which
    // would be a second entry beside EFI.
    boot[71..82].copy_from_slice(b"NO NAME    ");
    boot[82..90].copy_from_slice(b"FAT32   ");
    boot[510..512].copy_from_slice(&[0x55, 0xaa]);
    let info = &mut fs[SECTOR..2 * SECTOR];
    put32(info, 0, 0x4161_5252);
    put32(info, 484, 0x6141_7272);
    put32(info, 488, u32_of(clusters - used)?);
    put32(info, 492, u32_of(2 + used)?);
    put32(info, 508, 0xaa55_0000);
    // The backups, at sectors 6 and 7.
    fs.copy_within(0..2 * SECTOR, 6 * SECTOR);

    let mut table = vec![0u32; 2 + used];
    table[0] = 0x0fff_fff8;
    table[1] = EOC;
    for t in &mut table[2..5] {
        *t = EOC;
    }
    // The file's clusters, each naming the next, the last the end.
    let end = table.len();
    for (c, t) in table.iter_mut().enumerate().skip(5) {
        *t = if c + 1 == end { EOC } else { u32_of(c + 1)? };
    }
    for copy in 0..2 {
        let at = (RESERVED + copy * fat) * SECTOR;
        for (i, t) in table.iter().enumerate() {
            put32(&mut fs, at + 4 * i, *t);
        }
    }
    let data = (RESERVED + 2 * fat) * SECTOR;
    let cluster = |n: usize| data + (n - 2) * SECTOR;
    let size = u32_of(file.len())?;
    let dirs: [(usize, Vec<[u8; 32]>); 3] = [
        (2, vec![entry(b"EFI        ", DIRECTORY, 3, 0)]),
        (
            3,
            vec![
                entry(b".          ", DIRECTORY, 3, 0),
                entry(b"..         ", DIRECTORY, 0, 0),
                entry(b"BOOT       ", DIRECTORY, 4, 0),
            ],
        ),
        (
            4,
            vec![
                entry(b".          ", DIRECTORY, 4, 0),
                entry(b"..         ", DIRECTORY, 3, 0),
                entry(b"BOOTX64 EFI", ARCHIVE, 5, size),
            ],
        ),
    ];
    for (n, entries) in dirs {
        for (i, e) in entries.iter().enumerate() {
            let at = cluster(n) + 32 * i;
            fs[at..at + 32].copy_from_slice(e);
        }
    }
    fs[cluster(5)..cluster(5) + file.len()].copy_from_slice(file);
    Ok(fs)
}

/// The one file of a FAT32 file system [`fat32`] wrote: its directories
/// hold `EFI`, `BOOT` and `BOOTX64.EFI` and nothing else.
pub fn fat32_file(fs: &[u8]) -> Result<Vec<u8>> {
    if fs.get(82..90) != Some(b"FAT32   ") || u16_at(fs, 11)? != 512 {
        return Err("the system partition is no FAT32 file system of 512-byte sectors".into());
    }
    let spc = usize::from(*fs.get(13).ok_or("cut short")?);
    let reserved = usize::from(u16_at(fs, 14)?);
    let fats = usize::from(fs[16]);
    let fat = usize_of(u32_at(fs, 36)?);
    let fat_at = reserved * SECTOR;
    let data = (reserved + fats * fat) * SECTOR;
    let bytes = spc * SECTOR;
    let chain = |first: u32, limit: usize| -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut c = first;
        while (2..0x0fff_fff8).contains(&c) {
            let at = data + (usize_of(c) - 2) * bytes;
            out.extend_from_slice(fs.get(at..at + bytes).ok_or("a cluster lies outside it")?);
            if out.len() > limit {
                return Err("a chain of clusters is longer than its file".into());
            }
            c = u32_at(fs, fat_at + 4 * usize_of(c))? & 0x0fff_ffff;
        }
        Ok(out)
    };
    let only = |dir: &[u8], name: &[u8; 11]| -> Result<(u32, u32)> {
        let names: Vec<&[u8]> = dir
            .chunks(32)
            .take_while(|e| e[0] != 0)
            .filter(|e| e[0] != 0xe5 && e[0] != b'.')
            .map(|e| &e[..11])
            .collect();
        let shown: Vec<String> = names
            .iter()
            .map(|n| String::from_utf8_lossy(n).trim().to_owned())
            .collect();
        if names != [&name[..]] {
            return Err(format!(
                "a directory holds {shown:?}, where it holds {:?} alone",
                String::from_utf8_lossy(name).trim()
            ));
        }
        let e = dir
            .chunks(32)
            .find(|e| &e[..11] == name)
            .ok_or("no entry")?;
        Ok((
            (u32::from(u16_at(e, 20)?) << 16) | u32::from(u16_at(e, 26)?),
            u32_at(e, 28)?,
        ))
    };
    let root = chain(u32_at(fs, 44)?, fs.len())?;
    let (efi, _) = only(&root, b"EFI        ")?;
    let (boot, _) = only(&chain(efi, fs.len())?, b"BOOT       ")?;
    let (file, size) = only(&chain(boot, fs.len())?, b"BOOTX64 EFI")?;
    let mut data = chain(file, usize_of(size) + bytes)?;
    if data.len() < usize_of(size) {
        return Err("BOOTX64.EFI's clusters are fewer than its size".into());
    }
    data.truncate(usize_of(size));
    Ok(data)
}

// -------------------------------------------------------------------- GPT

/// The EFI system partition's type.
const ESP_TYPE: &str = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B";
/// The partition's first sector: 1 MiB in, as sgdisk aligns it.
const FIRST: usize = 2048;
/// The partition entries: 128 of 128 bytes, 32 sectors.
const ENTRIES: usize = 128;

/// A GPT disk whose one partition, an EFI system partition, is `esp`, with
/// 1 MiB before and after it as the driver's disk has: a protective MBR,
/// both headers and both entry arrays.
fn gpt(esp: &[u8], seed: &[u8]) -> Vec<u8> {
    let sectors = (esp.len() + 2 * MIB) / SECTOR;
    let last = sectors - 1;
    let mut disk = vec![0u8; sectors * SECTOR];
    // The protective MBR: one partition of type EE over the whole disk.
    let mbr = &mut disk[..SECTOR];
    mbr[446 + 1..446 + 4].copy_from_slice(&[0x00, 0x02, 0x00]);
    mbr[446 + 4] = 0xee;
    mbr[446 + 5..446 + 8].copy_from_slice(&[0xff, 0xff, 0xff]);
    put32(mbr, 446 + 8, 1);
    put32(mbr, 446 + 12, u32::try_from(last).unwrap_or(u32::MAX));
    mbr[510..512].copy_from_slice(&[0x55, 0xaa]);

    let mut entries = vec![0u8; ENTRIES * 128];
    entries[..16].copy_from_slice(&guid(ESP_TYPE));
    entries[16..32].copy_from_slice(&derived_guid(seed, "gpt partition"));
    put64(&mut entries, 32, FIRST as u64);
    put64(&mut entries, 40, (FIRST + esp.len() / SECTOR - 1) as u64);
    for (i, c) in "EFI System Partition".encode_utf16().enumerate() {
        put16(&mut entries, 56 + 2 * i, c);
    }
    let entries_crc = crc32(&entries);
    let disk_guid = derived_guid(seed, "gpt disk");
    let header = |me: usize, other: usize, array: usize| {
        let mut h = [0u8; 92];
        h[..8].copy_from_slice(b"EFI PART");
        put32(&mut h, 8, 0x0001_0000);
        put32(&mut h, 12, 92);
        put64(&mut h, 24, me as u64);
        put64(&mut h, 32, other as u64);
        put64(&mut h, 40, 34);
        put64(&mut h, 48, (last - 33) as u64);
        h[56..72].copy_from_slice(&disk_guid);
        put64(&mut h, 72, array as u64);
        put32(&mut h, 80, u32::try_from(ENTRIES).unwrap_or_default());
        put32(&mut h, 84, 128);
        put32(&mut h, 88, entries_crc);
        let sum = crc32(&h);
        put32(&mut h, 16, sum);
        h
    };
    let backup_array = last - 32;
    for (me, other, array) in [(1, last, 2), (last, 1, backup_array)] {
        disk[me * SECTOR..me * SECTOR + 92].copy_from_slice(&header(me, other, array));
        disk[array * SECTOR..array * SECTOR + entries.len()].copy_from_slice(&entries);
    }
    disk[FIRST * SECTOR..FIRST * SECTOR + esp.len()].copy_from_slice(esp);
    disk
}

/// The one partition of a GPT disk [`gpt`] wrote, which is an EFI system
/// partition; the headers' checksums are held.
pub fn gpt_partition(disk: &[u8]) -> Result<&[u8]> {
    let h = disk
        .get(SECTOR..SECTOR + 92)
        .ok_or("the disk is cut short")?;
    if &h[..8] != b"EFI PART" {
        return Err("the disk has no GPT header".into());
    }
    let mut zeroed = h.to_vec();
    zeroed[16..20].fill(0);
    if crc32(&zeroed) != u32_at(h, 16)? {
        return Err("the GPT header's checksum is wrong".into());
    }
    let array = usize::try_from(u64_at(h, 72)?).unwrap_or(usize::MAX) * SECTOR;
    let count = usize_of(u32_at(h, 80)?);
    let size = usize_of(u32_at(h, 84)?);
    let entries = disk
        .get(array..array + count * size)
        .ok_or("the partition entries lie outside the disk")?;
    if crc32(entries) != u32_at(h, 88)? {
        return Err("the partition entries' checksum is wrong".into());
    }
    let used: Vec<&[u8]> = entries
        .chunks(size)
        .filter(|e| e[..16] != [0; 16])
        .collect();
    let [e] = used[..] else {
        return Err(format!("the disk has {} partitions, not one", used.len()));
    };
    if e[..16] != guid(ESP_TYPE) {
        return Err("its partition is no EFI system partition".into());
    }
    let first = usize::try_from(u64_at(e, 32)?).unwrap_or(usize::MAX);
    let end = usize::try_from(u64_at(e, 40)?).unwrap_or(usize::MAX);
    disk.get(first * SECTOR..(end + 1) * SECTOR)
        .ok_or_else(|| "the partition lies outside the disk".into())
}

// ------------------------------------------------------------------- VHDX

const BAT_GUID: &str = "2DC27766-F623-4200-9D64-115E9BFD4A08";
const METADATA_GUID: &str = "8B7CA206-4790-4B9A-B8FE-575F050F886E";
const FILE_PARAMETERS: &str = "CAA16737-FA36-4D43-B3B6-33F0AA44E76B";
const VIRTUAL_DISK_SIZE: &str = "2FA54224-CD1B-4876-B211-5DBED83BF4B8";
const PAGE_83: &str = "BECA12AB-B2E6-4523-93EF-C309E000C746";
const LOGICAL_SECTOR: &str = "8141BF1D-A96F-4709-BA47-F233A8FAAB5F";
const PHYSICAL_SECTOR: &str = "CDA348C7-445D-4471-9CC9-E9885251C556";

/// The block size qemu-img gives a disk this small, which Hyper-V boots
/// the driver's disk from.
const BLOCK: usize = 8 * MIB;
/// Where the regions are: the log, the metadata, the block allocation
/// table and the data, each 1 MiB aligned, as qemu-img lays them out.
const LOG_AT: usize = MIB;
const METADATA_AT: usize = 2 * MIB;
const BAT_AT: usize = 3 * MIB;
const DATA_AT: usize = 4 * MIB;
/// A payload block wholly in the file.
const FULLY_PRESENT: u64 = 6;

/// `raw` as a fixed VHDX: every block allocated, in order, after the
/// headers. Its log is empty (no log GUID), so nothing is replayed.
fn vhdx(raw: &[u8], seed: &[u8]) -> Result<Vec<u8>> {
    let blocks = raw.len().div_ceil(BLOCK);
    let mut f = vec![0u8; DATA_AT + blocks * BLOCK];
    f[..8].copy_from_slice(b"vhdxfile");
    for (i, c) in "buildwarden-relay".encode_utf16().enumerate() {
        put16(&mut f, 8 + 2 * i, c);
    }
    for (at, sequence) in [(64 * 1024, 1), (128 * 1024, 2)] {
        let h = &mut f[at..at + 4096];
        h[..4].copy_from_slice(b"head");
        put64(h, 8, sequence);
        h[16..32].copy_from_slice(&derived_guid(seed, "vhdx file write"));
        h[32..48].copy_from_slice(&derived_guid(seed, "vhdx data write"));
        put16(h, 66, 1);
        put32(h, 68, u32_of(MIB)?);
        put64(h, 72, LOG_AT as u64);
        let sum = crc32c(h);
        put32(h, 4, sum);
    }
    for at in [192 * 1024, 256 * 1024] {
        let r = &mut f[at..at + 64 * 1024];
        r[..4].copy_from_slice(b"regi");
        put32(r, 8, 2);
        for (i, (id, offset)) in [(BAT_GUID, BAT_AT), (METADATA_GUID, METADATA_AT)]
            .into_iter()
            .enumerate()
        {
            let e = 16 + 32 * i;
            r[e..e + 16].copy_from_slice(&guid(id));
            put64(r, e + 16, offset as u64);
            put32(r, e + 24, u32_of(MIB)?);
            put32(r, e + 28, 1);
        }
        let sum = crc32c(r);
        put32(r, 4, sum);
    }
    let m = &mut f[METADATA_AT..METADATA_AT + MIB];
    m[..8].copy_from_slice(b"metadata");
    let page83 = derived_guid(seed, "vhdx page 83");
    // Each item: its id, its bytes, and its flags: 4 required, 2 of the
    // virtual disk.
    let items: [(&str, Vec<u8>, u32); 5] = [
        (
            FILE_PARAMETERS,
            [u32_of(BLOCK)?.to_le_bytes(), 1u32.to_le_bytes()].concat(),
            4,
        ),
        (
            VIRTUAL_DISK_SIZE,
            (raw.len() as u64).to_le_bytes().to_vec(),
            6,
        ),
        (PAGE_83, page83.to_vec(), 6),
        (LOGICAL_SECTOR, 512u32.to_le_bytes().to_vec(), 6),
        (PHYSICAL_SECTOR, 4096u32.to_le_bytes().to_vec(), 6),
    ];
    put16(m, 10, u16::try_from(items.len()).unwrap_or_default());
    let mut data = 64 * 1024;
    for (i, (id, bytes, flags)) in items.iter().enumerate() {
        let e = 32 + 32 * i;
        m[e..e + 16].copy_from_slice(&guid(id));
        put32(m, e + 16, u32_of(data)?);
        put32(m, e + 20, u32_of(bytes.len())?);
        put32(m, e + 24, *flags);
        m[data..data + bytes.len()].copy_from_slice(bytes);
        data += bytes.len();
    }
    // One entry per payload block: a sector bitmap entry would follow
    // every chunk of 2^23 * 512 / BLOCK = 512 of them, more than there are.
    for b in 0..blocks {
        let offset_mib = ((DATA_AT + b * BLOCK) / MIB) as u64;
        put64(&mut f, BAT_AT + 8 * b, (offset_mib << 20) | FULLY_PRESENT);
    }
    f[DATA_AT..DATA_AT + raw.len()].copy_from_slice(raw);
    Ok(f)
}

/// The disk a VHDX holds, read by its headers as MS-VHDX gives them, of
/// one written by [`vhdx`]: fixed, no log to replay, no parent.
pub fn vhdx_disk(file: &[u8]) -> Result<Vec<u8>> {
    if file.get(..8) != Some(b"vhdxfile") {
        return Err("it is no VHDX file".into());
    }
    let check = |at: usize, len: usize, sig: &[u8], what: &str| -> Result<&[u8]> {
        let bytes = file
            .get(at..at + len)
            .ok_or_else(|| format!("its {what} is cut short"))?;
        let mut zeroed = bytes.to_vec();
        zeroed[4..8].fill(0);
        if &bytes[..sig.len()] != sig || crc32c(&zeroed) != u32_at(bytes, 4)? {
            return Err(format!("its {what} is not whole"));
        }
        Ok(bytes)
    };
    let header = check(64 * 1024, 4096, b"head", "first header")?;
    check(128 * 1024, 4096, b"head", "second header")?;
    if header[48..64] != [0; 16] {
        return Err("it has a log to replay".into());
    }
    let table = check(192 * 1024, 64 * 1024, b"regi", "region table")?;
    let region = |id: &str| -> Result<usize> {
        (0..usize_of(u32_at(table, 8)?))
            .map(|i| 16 + 32 * i)
            .find(|e| table[*e..*e + 16] == guid(id))
            .map(|e| u64_at(table, e + 16).map(|v| usize::try_from(v).unwrap_or(usize::MAX)))
            .ok_or_else(|| format!("its region table has no region {id}"))?
    };
    let (bat, meta) = (region(BAT_GUID)?, region(METADATA_GUID)?);
    let meta = file
        .get(meta..meta + MIB)
        .ok_or("its metadata lies outside it")?;
    if &meta[..8] != b"metadata" {
        return Err("its metadata region has no table".into());
    }
    let item = |id: &str| -> Result<&[u8]> {
        let e = (0..usize::from(u16_at(meta, 10)?))
            .map(|i| 32 + 32 * i)
            .find(|e| meta[*e..*e + 16] == guid(id))
            .ok_or_else(|| format!("its metadata has no item {id}"))?;
        let (at, len) = (
            usize_of(u32_at(meta, e + 16)?),
            usize_of(u32_at(meta, e + 20)?),
        );
        meta.get(at..at + len)
            .ok_or_else(|| format!("its item {id} lies outside it"))
    };
    let parameters = item(FILE_PARAMETERS)?;
    let block = usize_of(u32_at(parameters, 0)?);
    if u32_at(parameters, 4)? & 2 != 0 {
        return Err("it is a differencing disk".into());
    }
    let size = usize::try_from(u64_at(item(VIRTUAL_DISK_SIZE)?, 0)?).unwrap_or(usize::MAX);
    let logical = usize_of(u32_at(item(LOGICAL_SECTOR)?, 0)?);
    if !block.is_power_of_two() || block < MIB || logical == 0 {
        return Err(format!("its block size {block} is not one MS-VHDX allows"));
    }
    let ratio = (1usize << 23) * logical / block;
    let mut disk = vec![0u8; size.div_ceil(block) * block];
    for index in 0..size.div_ceil(block) {
        let entry = u64_at(file, bat + 8 * (index + index / ratio))?;
        match entry & 7 {
            FULLY_PRESENT => {
                let at = usize::try_from(entry >> 20).unwrap_or(usize::MAX) * MIB;
                let data = file.get(at..at + block).ok_or("a block lies outside it")?;
                disk[index * block..(index + 1) * block].copy_from_slice(data);
            }
            // Not present, undefined, zero or unmapped: zeros.
            0..=3 => {}
            state => return Err(format!("its block {index} has the state {state}")),
        }
    }
    disk.truncate(size);
    Ok(disk)
}

// ------------------------------------------------------------------ whole

/// The boot disk of `uki`: a GPT disk with one FAT32 EFI system partition
/// holding it as `\EFI\BOOT\BOOTX64.EFI`, as a fixed VHDX. `seed` gives every
/// identifier in it.
pub fn boot_disk(uki: &[u8], seed: &[u8]) -> Result<Vec<u8>> {
    let id = derived_guid(seed, "fat volume");
    let esp = fat32(
        uki,
        u32_of(FIRST)?,
        u32::from_le_bytes([id[0], id[1], id[2], id[3]]),
    )?;
    vhdx(&gpt(&esp, seed), seed)
}

/// What a boot disk holds: its one file, read back through the VHDX, the GPT
/// and the FAT.
pub fn boot_file(disk: &[u8]) -> Result<Vec<u8>> {
    let raw = vhdx_disk(disk).map_err(|e| format!("appliance.vhdx: {e}"))?;
    let esp = gpt_partition(&raw).map_err(|e| format!("appliance.vhdx's disk: {e}"))?;
    fat32_file(esp).map_err(|e| format!("appliance.vhdx's system partition: {e}"))
}

/// A GUID's text, for messages and the tests.
#[cfg(test)]
fn guid_text(g: &[u8; 16]) -> String {
    use std::fmt::Write as _;
    let mut b = *g;
    b[0..4].reverse();
    b[4..6].reverse();
    b[6..8].reverse();
    let mut s = String::new();
    for (i, x) in b.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            s.push('-');
        }
        let _ = write!(s, "{x:02X}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PE32+ image as small as the stub's form allows: headers of 0x400
    /// bytes with one section, `.text`, at 0x1000.
    fn stub() -> Vec<u8> {
        let mut s = vec![0u8; 0x600];
        s[..2].copy_from_slice(b"MZ");
        put32(&mut s, 0x3c, 0x80);
        s[0x80..0x84].copy_from_slice(b"PE\0\0");
        let coff = 0x84;
        put16(&mut s, coff, 0x8664);
        put16(&mut s, coff + 2, 1);
        put16(&mut s, coff + 16, 240);
        let o = coff + 20;
        put16(&mut s, o, 0x20b);
        put32(&mut s, o + 32, 0x1000);
        put32(&mut s, o + 36, 0x200);
        put32(&mut s, o + 56, 0x2000);
        put32(&mut s, o + 60, 0x400);
        let t = o + 240;
        s[t..t + 5].copy_from_slice(b".text");
        put32(&mut s, t + 8, 0x10);
        put32(&mut s, t + 12, 0x1000);
        put32(&mut s, t + 16, 0x200);
        put32(&mut s, t + 20, 0x400);
        s[0x400..0x410].copy_from_slice(b"the stub's code.");
        s
    }

    #[test]
    fn the_sections_added_are_read_back_in_order() {
        let uki = add_sections(
            &stub(),
            &[(".cmdline", b"console=ttyS0"), (".linux", &[7; 0x1234])],
        )
        .unwrap();
        let got = sections(&uki).unwrap();
        let names: Vec<&str> = got.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, [".text", ".cmdline", ".linux"]);
        assert_eq!(got[1].1, b"console=ttyS0");
        assert_eq!(got[2].1, vec![7; 0x1234]);
        // Each at the next free address of the image, which grows to hold
        // them.
        let p = pe(&uki).unwrap();
        let address = |i: usize| u32_at(&uki, p.table + 40 * i + 12).unwrap();
        assert_eq!([address(1), address(2)], [0x2000, 0x3000]);
        assert_eq!(u32_at(&uki, p.optional + 56).unwrap(), 0x5000);
        // A stub with no room for the headers is refused.
        // 14 fit in the headers beside .text: 0x188 + 15 * 40 <= 0x400.
        let many: Vec<Section> = (0..15).map(|_| (".x", &b""[..])).collect();
        assert!(add_sections(&stub(), &many[1..]).is_ok());
        assert!(
            add_sections(&stub(), &many)
                .unwrap_err()
                .contains("no room")
        );
    }

    #[test]
    fn the_crcs_are_the_standard_ones() {
        // The check values of both: CRC-32 and CRC-32C of "123456789".
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32c(b"123456789"), 0xe306_9283);
        assert_eq!(guid_text(&guid(ESP_TYPE)), ESP_TYPE);
        // The GPT type's mixed-endian bytes, as UEFI gives them.
        assert_eq!(guid(ESP_TYPE)[..4], [0x28, 0x73, 0x2a, 0xc1]);
    }

    /// The disk is its UKI and nothing else, read back through every layer;
    /// and the same UKI gives the same bytes, with identifiers derived from
    /// the seed alone.
    #[test]
    fn the_boot_disk_holds_its_file_alone_and_the_same_file_gives_the_same_disk() {
        let uki: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let disk = boot_disk(&uki, b"seed").unwrap();
        assert_eq!(boot_file(&disk).unwrap(), uki);
        assert_eq!(boot_disk(&uki, b"seed").unwrap(), disk);
        let other = boot_disk(&uki, b"other").unwrap();
        assert_ne!(other, disk, "the identifiers follow the seed");
        assert_eq!(boot_file(&other).unwrap(), uki);
        // The driver's layout: 64 MiB of partition, 1 MiB either side.
        let raw = vhdx_disk(&disk).unwrap();
        assert_eq!(raw.len(), 66 * MIB);
        assert_eq!(gpt_partition(&raw).unwrap().len(), 64 * MIB);
        // An empty file and one too large.
        assert_eq!(boot_file(&boot_disk(b"", b"s").unwrap()).unwrap(), b"");
        assert!(
            boot_disk(&vec![0; 64 * MIB], b"s")
                .unwrap_err()
                .contains("more than")
        );
    }

    #[test]
    fn a_disk_unlike_one_written_here_is_refused_by_name() {
        let uki = b"a small uki".to_vec();
        let disk = boot_disk(&uki, b"seed").unwrap();
        let mut bad = disk.clone();
        bad[64 * 1024 + 100] ^= 1;
        assert_eq!(
            vhdx_disk(&bad).unwrap_err(),
            "its first header is not whole"
        );
        let raw = vhdx_disk(&disk).unwrap();
        let mut bad = raw.clone();
        bad[2 * SECTOR] ^= 1;
        assert_eq!(
            gpt_partition(&bad).unwrap_err(),
            "the partition entries' checksum is wrong"
        );
        // A second file beside BOOTX64.EFI.
        let mut esp = gpt_partition(&raw).unwrap().to_vec();
        let fat = fat_sectors(esp.len() / SECTOR);
        let boot = (RESERVED + 2 * fat + 2) * SECTOR;
        esp[boot + 96..boot + 128].copy_from_slice(&entry(b"OTHER   EFI", ARCHIVE, 5, 1));
        let err = fat32_file(&esp).unwrap_err();
        assert!(err.contains(r#"["BOOTX64 EFI", "OTHER   EFI"]"#), "{err}");
    }
}
