//! The appliance's Hyper-V variant (docs/running.md, "The Hyper-V
//! variant"): `x86_64` alone, built on Linux. A generation 2 VM boots only
//! from UEFI and gives the host no per-boot command line, so the variant is
//! one UKI on a small fixed VHDX, and its keys come on the relay seed.
//!
//! `appliance build -platform hyperv` builds the common `x86_64` image, then
//! the variant from the same kernel, init and relay, with the further
//! modules of `appliance/modules-hyperv`, to
//! `target/appliance/x86_64-hyperv/{initramfs,BOOTX64.EFI,appliance.vhdx,manifest.json}`.
//! The UKI's stub is Alpine's `systemd-efistub` of the pinned release's
//! branch: the kernel's own EFI stub takes its command line and initrd from
//! the firmware's load options, which a generation 2 VM's default boot
//! entry does not give.
//!
//! `appliance check -platform hyperv` holds the files to their manifest,
//! reads the disk back, and boots it under qemu with OVMF: with no `VMBus`
//! there, the variant's first module cannot load, and that stop is as far
//! as qemu reaches. The seed's path is the init's unit tests' and
//! windows-hyperv's.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::check::{End, Vm, accelerator};
use super::{
    Download, Kind, MIRROR, branch, dir, disk, fetch, file_entry, sha256, source, verify_files,
};
use crate::Result;
use crate::cmd::Cmd;

/// The one architecture of the variant.
pub const ARCH: &str = "x86_64";

/// Its directory under `target/appliance/`, and its artifact's name after
/// `appliance-`.
pub const NAME: &str = "x86_64-hyperv";

/// Its files, the manifest last.
pub const FILES: [&str; 4] = [
    "initramfs",
    "BOOTX64.EFI",
    "appliance.vhdx",
    "manifest.json",
];

/// The UKI's fixed command line. `warden.keys=seed`: the keys are on the
/// relay seed alone. No `panic=`: a VM that resets is started again, and
/// would offer its claim a second time with the same token; one that halts
/// is the driver's timeout.
pub const CMDLINE: &str = "console=ttyS0 quiet warden.keys=seed";

/// The stub's package, and the stub's path in it.
const PACKAGE: &str = "systemd-efistub";
const STUB: &str = "usr/lib/systemd/boot/efi/linuxx64.efi.stub";

/// What the package's own metadata must say of it: the recipe it is built by,
/// and its licence, both of which appliance/stub-source-offer.txt states.
const ORIGIN: &str = "systemd-boot";
const LICENSE: &str = "LGPL-2.1-or-later";

/// The file of an apk that holds its metadata, `<key> = <value>` lines.
const PKGINFO: &str = ".PKGINFO";

/// The lists of modules the variant loads, in order.
const LISTS: [&str; 2] = ["appliance/modules", "appliance/modules-hyperv"];

/// Where Alpine has a build of the stub's package in a release's branch.
pub fn efistub_url(alpine: &str, version: &str) -> String {
    format!(
        "{MIRROR}/v{}/main/{ARCH}/{PACKAGE}-{version}.apk",
        branch(alpine)
    )
}

/// The package's version a pinned URL names, which must be the one
/// Alpine's layout gives a build of it in `alpine`'s branch.
pub fn efistub_version(url: &str, alpine: &str) -> Result<String> {
    let want = efistub_url(alpine, "<version>");
    let (head, tail) = want.split_once("<version>").unwrap_or_default();
    let version = url
        .strip_prefix(head)
        .and_then(|v| v.strip_suffix(tail))
        .filter(|v| {
            v.split_once("-r").is_some_and(|(release, build)| {
                !release.is_empty()
                    && release
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._".contains(&b))
                    && !build.is_empty()
                    && build.bytes().all(|b| b.is_ascii_digit())
            })
        })
        .ok_or_else(|| {
            format!(
                "the url {url:?} is not {want:?}, which Alpine's layout gives the release's branch"
            )
        })?;
    Ok(version.to_string())
}

/// The version of the stub's package that a branch's `APKINDEX` names.
/// Alpine keeps only the newest build of a package, so there is one.
pub fn index_version(index: &str) -> Option<String> {
    index.split("\n\n").find_map(|stanza| {
        let mut lines = stanza.lines();
        lines
            .clone()
            .any(|l| l == format!("P:{PACKAGE}"))
            .then(|| lines.find_map(|l| l.strip_prefix("V:")).map(str::to_string))?
    })
}

/// The value of `key` in a package's metadata, or `unknown`.
fn metadata<'a>(pkginfo: &'a str, key: &str) -> &'a str {
    pkginfo
        .lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix(" = "))
        .unwrap_or("unknown")
}

/// Refuses a package that is not what the offer of its source says: `pkginfo`
/// is the metadata of the one at `url`.
fn as_offered(pkginfo: &str, url: &str) -> Result {
    let (origin, license) = (metadata(pkginfo, "origin"), metadata(pkginfo, "license"));
    if origin != ORIGIN {
        return Err(format!(
            "appliance build: {url} is {PACKAGE} of {origin}, not {ORIGIN}: appliance/stub-source-offer.txt names {ORIGIN}'s recipe; update it and this check"
        ));
    }
    if license != LICENSE {
        return Err(format!(
            "appliance build: {url} is licensed {license}, not {LICENSE}: appliance/stub-source-offer.txt says {LICENSE}; update it and this check"
        ));
    }
    Ok(())
}

/// The commit of Alpine's tree the package at `url` was built at, by its own
/// metadata `pkginfo`: where the recipe of that very build is, which the offer
/// links. Anything but a whole commit is refused, as abuild's `<commit>-dirty`
/// of a tree with changes of its own: the link would not name the source.
fn recipe_commit(pkginfo: &str, url: &str) -> Result<String> {
    let commit = metadata(pkginfo, "commit");
    if commit.len() != 40
        || !commit
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(format!(
            "{url} gives {commit:?} as the commit of its recipe, not 40 lowercase hex digits: appliance/stub-source-offer.txt cannot link the stub's source"
        ));
    }
    Ok(commit.to_string())
}

/// Unpacks the metadata of `apk`, the package at `url`, and `files` of it
/// into `work`, and returns the metadata.
fn unpack(work: &Path, apk: &Path, url: &str, files: &[&str]) -> Result<String> {
    let mut tar = Cmd::new("tar", work);
    // An apk's headers carry keys of Alpine's own, which GNU tar names and
    // skips; macOS's tar, where only `update` gets here, has no such option.
    if std::env::consts::OS == "linux" {
        tar = tar.args(["--warning=no-unknown-keyword"]);
    }
    tar.args(["-xzf"])
        .args([apk.as_os_str()])
        .args([PKGINFO])
        .args(files)
        .run()?;
    std::fs::read_to_string(work.join(PKGINFO))
        .map_err(|e| format!("cannot read {PKGINFO} of {url}: {e}"))
}

/// The newest build of the stub's package in `alpine`'s branch, with the
/// sha256 of its download, and the commit of its recipe.
pub fn latest_efistub(root: &Path, cache: &Path, alpine: &str) -> Result<(Download, String)> {
    let index_url = format!("{MIRROR}/v{}/main/{ARCH}/APKINDEX.tar.gz", branch(alpine));
    let work = root.join("target/appliance/work/update");
    std::fs::create_dir_all(&work).map_err(|e| format!("cannot create {}: {e}", work.display()))?;
    Cmd::new("curl", &work)
        .args(["-sSfL", "--retry", "3", "-o", "APKINDEX.tar.gz", &index_url])
        .run()?;
    Cmd::new("tar", &work)
        .args(["-xzf", "APKINDEX.tar.gz", "APKINDEX"])
        .run()?;
    let index = std::fs::read_to_string(work.join("APKINDEX"))
        .map_err(|e| format!("cannot read {index_url}'s APKINDEX: {e}"))?;
    let version =
        index_version(&index).ok_or_else(|| format!("{index_url} names no package {PACKAGE}"))?;
    let url = efistub_url(alpine, &version);
    let file = cache.join(format!("update-{PACKAGE}-{version}.apk"));
    Cmd::new("curl", cache)
        .args(["-sSfL", "--retry", "3", "-o"])
        .args([file.as_os_str()])
        .args([&url])
        .run()?;
    let sha256 = sha256(&file)?;
    let commit = recipe_commit(&unpack(&work, &file, &url, &[])?, &url)?;
    let _ = std::fs::remove_dir_all(&work);
    let _ = std::fs::remove_file(&file);
    Ok((Download { url, sha256 }, commit))
}

/// `appliance build -platform hyperv [-arch x86_64]`.
pub fn build(root: &Path, arch: Option<&str>) -> Result {
    if arch.is_some_and(|a| a != ARCH) {
        return Err("appliance build: -platform hyperv is for x86_64 alone".into());
    }
    if std::env::consts::OS != "linux" {
        return Err("appliance build -platform hyperv runs on Linux".into());
    }
    super::build(root, Some(ARCH))?;
    let image = super::assemble(root, ARCH, &LISTS, NAME)?;
    let pin = image
        .pins
        .efistub
        .clone()
        .ok_or("pins.toml [appliance.x86_64] has no efistub")?;
    let version = efistub_version(&pin.url, &image.pins.alpine)?;
    let apk = fetch(&root.join("target/appliance/cache"), &pin).map_err(|e| {
        format!("{e}; Alpine keeps only a package's newest build, so a pinned one can stop resolving: run `cargo xtask appliance update`")
    })?;
    let pkginfo = unpack(&image.work, &apk, &pin.url, &[STUB])?;
    as_offered(&pkginfo, &pin.url)?;
    let commit = recipe_commit(&pkginfo, &pin.url)?;
    let stub = std::fs::read(image.work.join(STUB))
        .map_err(|e| format!("cannot read {STUB} of {}: {e}", pin.url))?;
    let osrel = format!(
        "ID=buildwarden-relay\nNAME=\"BuildWarden relay\"\nVERSION_ID={}\n",
        crate::release::version()?
    );
    // ukify's order: the small sections first, the kernel last.
    let uki = disk::add_sections(
        &stub,
        &[
            (".osrel", osrel.as_bytes()),
            (".cmdline", CMDLINE.as_bytes()),
            (".initrd", &image.initramfs),
            (".linux", &image.kernel),
        ],
    )
    .map_err(|e| format!("the UKI: {e}"))?;
    let uki_sum = image.digest(&uki)?;
    // Every identifier of the disk is of the UKI: the same UKI, the same
    // disk.
    let vhdx = disk::boot_disk(&uki, uki_sum.as_bytes())?;
    let parts = Parts {
        uki: &uki,
        uki_sum: &uki_sum,
        version: &version,
        pin: &pin,
        stub_sum: &image.digest(&stub)?,
        offer: &source::stub_offer(root, &image.pins, &version, &commit)?,
        disk: &vhdx,
        disk_sum: &image.digest(&vhdx)?,
    };
    let manifest = manifest(&image.manifest()?, &parts)?;
    let out = dir(root, NAME);
    for (name, data) in
        FILES
            .into_iter()
            .zip([&image.initramfs[..], &uki, &vhdx, manifest.as_bytes()])
    {
        super::write(&out.join(name), data)?;
    }
    println!(
        "appliance: built target/appliance/{NAME}/{{{}}}: an initramfs of {} files, {} bytes, in a UKI of {} bytes on {PACKAGE} {version}'s stub, on a fixed VHDX of {} bytes",
        FILES.join(","),
        image.files(),
        image.initramfs.len(),
        uki.len(),
        vhdx.len()
    );
    image.done()
}

/// What the variant's manifest says beyond the common one.
struct Parts<'a> {
    uki: &'a [u8],
    uki_sum: &'a str,
    version: &'a str,
    pin: &'a Download,
    stub_sum: &'a str,
    /// The source of the stub and the offer of it ([`source::stub_offer`]).
    offer: &'a str,
    disk: &'a [u8],
    disk_sum: &'a str,
}

/// The common manifest of the variant's kernel and initramfs, with two
/// more keys, `uki` and `disk`. It ends as every manifest does.
fn manifest(common: &str, p: &Parts) -> Result<String> {
    let body = common
        .strip_suffix(super::MANIFEST_END)
        .ok_or("the common manifest is not whole")?;
    Ok(format!(
        r#"{body}  }},
  "uki": {{
    {uki},
    "cmdline": "{CMDLINE}",
    "stub": {{
      "package": "{PACKAGE}",
      "version": "{version}",
      "source": {{
        "url": "{url}",
        "sha256": "{sha256}",
        "path": "{STUB}",
        "path_sha256": "{stub}"
      }},
      "license": "{LICENSE}",
      "source_offer": "{offer}"
    }}
  }},
  "disk": {{
    {disk},
    "format": "vhdx-fixed",
    "esp_mib": {esp}
{end}"#,
        uki = file_entry("BOOTX64.EFI", p.uki.len() as u64, p.uki_sum),
        version = p.version,
        url = p.pin.url,
        sha256 = p.pin.sha256,
        stub = p.stub_sum,
        offer = p.offer.replace('\n', "\\n"),
        disk = file_entry("appliance.vhdx", p.disk.len() as u64, p.disk_sum),
        esp = disk::ESP_MIB,
        end = super::MANIFEST_END,
    ))
}

/// `appliance check -platform hyperv`, on Linux.
pub fn check(root: &Path) -> Result {
    if std::env::consts::OS != "linux" {
        return Err("appliance check -platform hyperv runs on Linux".into());
    }
    let dir = dir(root, NAME);
    let kind = Kind {
        name: NAME,
        files: &FILES,
        build: "cargo xtask appliance build -platform hyperv",
        what: "appliance's Hyper-V variant",
    };
    let sum = verify_files(&dir, ARCH, &kind, sha256)?;
    println!(
        "appliance check: ok: the files are the ones manifest.json describes; its sha256 is {sum}"
    );
    let work = root
        .join("target/appliance/work")
        .join(format!("check-{NAME}"));
    std::fs::create_dir_all(&work).map_err(|e| format!("cannot create {}: {e}", work.display()))?;
    let read = |name: &str| {
        std::fs::read(dir.join(name))
            .map_err(|e| format!("cannot read target/appliance/{NAME}/{name}: {e}"))
    };
    let manifest = String::from_utf8_lossy(&read("manifest.json")?).into_owned();
    let uki = read("BOOTX64.EFI")?;
    let digest = |data: &[u8]| super::digest(&work, data);
    sections_are_the_manifests(
        &disk::boot_file(&read("appliance.vhdx")?)?,
        &uki,
        &read("initramfs")?,
        &manifest,
        digest,
    )?;
    println!(
        "appliance check: ok: appliance.vhdx holds BOOTX64.EFI alone, and its sections are the manifest's"
    );
    let line = boot(&dir, &work)?;
    println!("appliance check: ok: under UEFI with no `VMBus`: `{line}`, then power-off");
    std::fs::remove_dir_all(&work).map_err(|e| format!("cannot remove {}: {e}", work.display()))
}

/// Holds the disk's one file to BOOTX64.EFI, and the UKI's sections to the
/// manifest: its command line, the manifest's kernel, and the initramfs
/// beside it, which the manifest describes.
fn sections_are_the_manifests(
    on_disk: &[u8],
    uki: &[u8],
    initramfs: &[u8],
    manifest: &str,
    digest: impl Fn(&[u8]) -> Result<String>,
) -> Result {
    if on_disk != uki {
        return Err("appliance.vhdx's BOOTX64.EFI is not the BOOTX64.EFI beside it".into());
    }
    let sections = disk::sections(uki).map_err(|e| format!("BOOTX64.EFI: {e}"))?;
    let section = |name: &str| {
        let found: Vec<&Vec<u8>> = sections
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, d)| d)
            .collect();
        match found[..] {
            [data] => Ok(data),
            _ => Err(format!(
                "BOOTX64.EFI has {} sections {name}, not one",
                found.len()
            )),
        }
    };
    let cmdline = String::from_utf8_lossy(section(".cmdline")?).into_owned();
    if !manifest.contains(&format!(r#""cmdline": "{cmdline}""#)) || cmdline != CMDLINE {
        return Err(format!(
            "BOOTX64.EFI's command line is {cmdline:?}, not the manifest's {CMDLINE:?}"
        ));
    }
    let linux = section(".linux")?;
    let sum = digest(linux)?;
    if !manifest.contains(&file_entry("vmlinuz", linux.len() as u64, &sum)) {
        return Err(format!(
            "BOOTX64.EFI's .linux has {} bytes and the sha256 {sum}, and is not the manifest's kernel",
            linux.len()
        ));
    }
    if section(".initrd")? != initramfs {
        return Err("BOOTX64.EFI's .initrd is not the initramfs the manifest describes".into());
    }
    Ok(())
}

/// The OVMF firmware: its code, and the variables it starts from, as
/// Ubuntu's `ovmf` installs them. Neither enrolls a Secure Boot key.
const OVMF: [(&str, &str); 2] = [
    (
        "/usr/share/OVMF/OVMF_CODE_4M.fd",
        "/usr/share/OVMF/OVMF_VARS_4M.fd",
    ),
    (
        "/usr/share/OVMF/OVMF_CODE.fd",
        "/usr/share/OVMF/OVMF_VARS.fd",
    ),
];

/// Boots the VHDX under OVMF with no CD and no NIC, read-only, and returns
/// the init's stop at the variant's first module, once the VM is off.
fn boot(dir: &Path, work: &Path) -> Result<String> {
    let (code, vars) = OVMF
        .iter()
        .find(|(code, vars)| Path::new(code).is_file() && Path::new(vars).is_file())
        .ok_or(
            "no OVMF firmware in /usr/share/OVMF: install it with `sudo apt-get install ovmf`",
        )?;
    let own_vars: PathBuf = work.join("OVMF_VARS.fd");
    std::fs::copy(vars, &own_vars).map_err(|e| format!("cannot copy {vars}: {e}"))?;
    let (accel, by) = accelerator();
    println!("appliance check: {NAME}, by {by}");
    let cpu = if accel == "tcg" { "max" } else { "host" };
    let mut command = Command::new("qemu-system-x86_64");
    command
        .args(["-machine", "q35", "-accel", accel, "-cpu", cpu, "-m", "512"])
        .arg("-drive")
        .arg(format!(
            "if=pflash,format=raw,unit=0,readonly=on,file={code}"
        ))
        .arg("-drive")
        .arg(format!(
            "if=pflash,format=raw,unit=1,file={}",
            own_vars.display()
        ))
        // Read-only: qemu would otherwise write the VHDX's headers.
        .arg("-drive")
        .arg(format!(
            "if=none,id=disk,format=vhdx,readonly=on,file={}",
            dir.join("appliance.vhdx").display()
        ))
        .args(["-device", "virtio-blk-pci,drive=disk"])
        .args([
            "-nodefaults",
            "-no-user-config",
            "-display",
            "none",
            "-no-reboot",
        ])
        .args(["-serial", "stdio"])
        .stdin(Stdio::null());
    let vm = Vm::start(&mut command)?;
    let stop = "init: stopped: loading hv_utils: ";
    let line = vm.awaits(stop, |console| {
        console
            .lines()
            .find(|l| l.starts_with(stop))
            .map(|l| l.trim_end().to_string())
    })?;
    // OVMF gives ACPI S5, so the init powers off here, as on Hyper-V:
    // there a reset would offer the claim again with the same token.
    vm.ends(&line, End::PowerOff)?;
    Ok(line)
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    #[test]
    fn the_stubs_url_is_the_branchs() {
        let url =
            "https://dl-cdn.alpinelinux.org/alpine/v3.25/main/x86_64/systemd-efistub-262.2-r0.apk";
        assert_eq!(efistub_url("3.25.0", "262.2-r0"), url);
        assert_eq!(efistub_version(url, "3.25.1").unwrap(), "262.2-r0");
        // Another branch, another architecture, another package, or no
        // build number.
        for (url, alpine) in [
            (url, "3.26.0"),
            (&url.replace("x86_64", "aarch64")[..], "3.25.0"),
            (&url.replace("efistub", "boot")[..], "3.25.0"),
            (&url.replace("-r0", "")[..], "3.25.0"),
            (&url.replace("/main/", "/community/")[..], "3.25.0"),
        ] {
            assert!(efistub_version(url, alpine).is_err(), "{url} {alpine}");
        }
    }

    #[test]
    fn the_index_names_the_stubs_newest_build() {
        let index = "C:Q1aaa=\nP:systemd-boot\nV:262.2-r0\nA:x86_64\n\nC:Q1bbb=\nP:systemd-efistub\nV:262.3-r1\nA:x86_64\n\n";
        assert_eq!(index_version(index).as_deref(), Some("262.3-r1"));
        assert_eq!(index_version("P:systemd-boot\nV:1-r0\n"), None);
    }

    // The offer states the recipe and the licence in its own words, so a
    // package of another would make it untrue without a build's saying so.
    #[test]
    fn a_stub_that_is_not_the_offer_s_is_refused() {
        let good = "# Generated by abuild\npkgname = systemd-efistub\norigin = systemd-boot\nlicense = LGPL-2.1-or-later\n";
        let url = "https://example.org/x.apk";
        assert_eq!(as_offered(good, url), Ok(()));
        for (from, to, says) in [
            (
                "origin = systemd-boot",
                "origin = stubbyboot",
                "appliance build: https://example.org/x.apk is systemd-efistub of stubbyboot, not systemd-boot: appliance/stub-source-offer.txt names systemd-boot's recipe; update it and this check",
            ),
            (
                "= LGPL-2.1-or-later",
                "= GPL-2.0-only",
                "appliance build: https://example.org/x.apk is licensed GPL-2.0-only, not LGPL-2.1-or-later: appliance/stub-source-offer.txt says LGPL-2.1-or-later; update it and this check",
            ),
            ("license = LGPL-2.1-or-later\n", "", "is licensed unknown"),
        ] {
            let err = as_offered(&good.replace(from, to), url).unwrap_err();
            assert!(err.contains(says), "{err}");
        }
    }

    // The offer links the recipe by this commit alone: one that names no whole
    // commit would leave the stub's source unlinked, or link something else.
    #[test]
    fn a_stub_s_recipe_is_at_the_commit_its_package_names() {
        let commit = "50f7468187e7dd81d9359fedbac8143e5a7ceb5f";
        let read = |line: &str| {
            recipe_commit(
                &format!("origin = systemd-boot\n{line}maintainer = x\n"),
                "https://example.org/x.apk",
            )
        };
        assert_eq!(read(&format!("commit = {commit}\n")).as_deref(), Ok(commit));
        for (line, gives) in [
            (String::new(), "\"unknown\"".to_string()),
            (
                format!("commit = {commit}-dirty\n"),
                format!("\"{commit}-dirty\""),
            ),
            ("commit = v3.25.0\n".into(), "\"v3.25.0\"".into()),
        ] {
            let err = read(&line).unwrap_err();
            assert!(
                err.starts_with(&format!(
                    "https://example.org/x.apk gives {gives} as the commit of its recipe"
                )),
                "{err}"
            );
        }
    }

    fn parts<'a>(uki: &'a [u8], disk: &'a [u8], pin: &'a Download) -> Parts<'a> {
        Parts {
            uki,
            uki_sum: "u",
            version: "262.2-r0",
            pin,
            stub_sum: "s",
            offer: "the terms\n\n- the source",
            disk,
            disk_sum: "d",
        }
    }

    /// The variant's manifest is the common one's keys and two more, and
    /// ends as every manifest does, so that the common check reads it.
    #[test]
    fn the_manifest_adds_the_uki_and_the_disk() {
        let pin = Download {
            url: efistub_url("3.25.0", "262.2-r0"),
            sha256: "p".into(),
        };
        let common =
            "{\n  \"arch\": \"x86_64\",\n  \"initramfs\": {\n    \"file\": \"initramfs\"\n  }\n}\n";
        let text = manifest(common, &parts(b"uki", b"disk", &pin)).unwrap();
        assert!(text.starts_with("{\n  \"arch\": \"x86_64\",\n  \"initramfs\": {\n    \"file\": \"initramfs\"\n  },\n  \"uki\": {\n"), "{text}");
        assert!(text.ends_with(super::super::MANIFEST_END));
        for want in [
            file_entry("BOOTX64.EFI", 3, "u"),
            file_entry("appliance.vhdx", 4, "d"),
            format!("\"cmdline\": \"{CMDLINE}\""),
            format!("\"path\": \"{STUB}\""),
            "\"license\": \"LGPL-2.1-or-later\",\n      \"source_offer\": \"the terms\\n\\n- the source\"\n    }".into(),
            "\"format\": \"vhdx-fixed\",\n    \"esp_mib\": 64\n".into(),
        ] {
            assert!(text.contains(&want), "{want} in {text}");
        }
        assert!(manifest("cut", &parts(b"", b"", &pin)).is_err());
    }

    /// A stub-shaped image: what `disk::add_sections` takes.
    fn stub() -> Vec<u8> {
        let mut s = vec![0u8; 0x400];
        s[..2].copy_from_slice(b"MZ");
        s[0x3c] = 0x80;
        s[0x80..0x84].copy_from_slice(b"PE\0\0");
        s[0x84 + 16] = 240;
        s[0x98..0x9a].copy_from_slice(&0x20b_u16.to_le_bytes());
        s[0x98 + 32..0x98 + 36].copy_from_slice(&0x1000_u32.to_le_bytes());
        s[0x98 + 36..0x98 + 40].copy_from_slice(&0x200_u32.to_le_bytes());
        s[0x98 + 60..0x98 + 64].copy_from_slice(&0x400_u32.to_le_bytes());
        s
    }

    /// The disk read back is held to the manifest: its file, the command
    /// line, the kernel and the initramfs, each refused by name.
    #[test]
    fn a_uki_unlike_its_manifest_is_refused() {
        let sum = |d: &[u8]| Ok(format!("{:064}", d.len()));
        let uki = |cmdline: &str, linux: &[u8], initrd: &[u8]| {
            disk::add_sections(
                &stub(),
                &[
                    (".cmdline", cmdline.as_bytes()),
                    (".initrd", initrd),
                    (".linux", linux),
                ],
            )
            .unwrap()
        };
        let manifest = format!(
            "{}\n\"cmdline\": \"{CMDLINE}\"",
            file_entry("vmlinuz", 6, &sum(b"kernel").unwrap())
        );
        let good = uki(CMDLINE, b"kernel", b"initrd");
        assert_eq!(
            sections_are_the_manifests(&good, &good, b"initrd", &manifest, sum),
            Ok(())
        );
        for (on_disk, beside, initramfs, says) in [
            (
                uki(CMDLINE, b"kernel", b"other"),
                good.clone(),
                &b"initrd"[..],
                "not the BOOTX64.EFI beside it",
            ),
            (
                uki("console=ttyS0", b"kernel", b"initrd"),
                Vec::new(),
                b"initrd",
                "command line is \"console=ttyS0\"",
            ),
            (
                uki(CMDLINE, b"kern", b"initrd"),
                Vec::new(),
                b"initrd",
                "is not the manifest's kernel",
            ),
            (
                good.clone(),
                Vec::new(),
                b"initrdx",
                ".initrd is not the initramfs",
            ),
        ] {
            let beside = if beside.is_empty() {
                on_disk.clone()
            } else {
                beside
            };
            let err = sections_are_the_manifests(&on_disk, &beside, initramfs, &manifest, sum)
                .unwrap_err();
            assert!(err.contains(says), "{err}");
        }
    }

    /// The variant loads the common modules first, in their order, then its
    /// own, `hv_utils` first of them so that the clock is the host's before
    /// anything else of the variant's runs; and no `VMBus` module is in the
    /// common list, where its failed load would stop every other boot.
    #[test]
    fn the_variant_loads_the_common_modules_then_hv_utils_first_of_its_own() {
        let common = super::super::module_names(include_str!("../../../appliance/modules"));
        let own = super::super::module_names(include_str!("../../../appliance/modules-hyperv"));
        assert_eq!(own, ["hv_utils", "hv_storvsc", "sr_mod", "isofs"]);
        for vmbus in ["hv_utils", "hv_storvsc"] {
            assert!(!common.iter().any(|m| m == vmbus), "{vmbus}");
        }
        // A modules.dep of the shape linux-virt's has: the network modules
        // and the firewall's, needing nothing here, and the variant's.
        let mut dep = common.iter().fold(String::new(), |mut dep, m| {
            let _ = writeln!(dep, "kernel/{m}.ko.gz:");
            dep
        });
        dep.push_str(
            "kernel/drivers/hv/hv_utils.ko.gz:
kernel/drivers/scsi/scsi_transport_fc.ko.gz:
kernel/drivers/scsi/hv_storvsc.ko.gz: kernel/drivers/scsi/scsi_transport_fc.ko.gz
kernel/drivers/cdrom/cdrom.ko.gz:
kernel/drivers/scsi/sr_mod.ko.gz: kernel/drivers/cdrom/cdrom.ko.gz
kernel/fs/isofs/isofs.ko.gz:
",
        );
        let wanted: Vec<String> = common.iter().chain(&own).cloned().collect();
        let order: Vec<String> = super::super::load_order(&wanted, &dep, "")
            .unwrap()
            .iter()
            .map(|p| super::super::module_name(p))
            .collect();
        assert_eq!(order[..common.len()], common[..]);
        assert_eq!(
            order[common.len()..],
            [
                "hv_utils",
                "scsi_transport_fc",
                "hv_storvsc",
                "cdrom",
                "sr_mod",
                "isofs"
            ]
        );
    }
}
