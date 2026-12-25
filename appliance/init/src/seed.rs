//! The relay seed: where the boot keys are on Hyper-V, whose generation 2
//! VMs give the host no per-boot kernel command line (docs/running.md, "The
//! Hyper-V variant"). It is an ISO 9660 CD, volume label `WARDENRELAY`, on
//! the VM's SCSI controller, holding one file, `warden-relay.conf`, of
//! `warden.<key>=<value>` lines ([`crate::keys::Given::read_seed`]). The
//! hyperv driver writes it for every build.
//!
//! The init reads it before any link is up: it waits for the CD, checks its
//! label, mounts it read-only, reads the file, at most 4 KiB, and unmounts
//! it. Nothing of it stays but the keys.

/// The seed's volume label.
pub const LABEL: &str = "WARDENRELAY";

/// The file of keys on it.
pub const FILE: &str = "warden-relay.conf";

/// The most of the file that is read: the driver's six lines are about 200
/// bytes.
pub const LIMIT: usize = 4096;

/// The CD, as the kernel gives it, or in the tests a record of the steps:
/// what must hold is that every mount is undone before the keys are
/// returned, which nothing outside the VM sees.
///
/// Each step's error says what failed, in the words the console gives it.
pub trait Cd {
    /// Waits, up to 10 s, until the CD is there.
    ///
    /// # Errors
    ///
    /// `no CD after 10 s`.
    fn wait(&mut self) -> Result<(), String>;
    /// The 2048 bytes of its primary volume descriptor (sector 16).
    ///
    /// # Errors
    ///
    /// The device does not open or read.
    fn descriptor(&mut self) -> Result<Vec<u8>, String>;
    /// Mounts it read-only.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn mount(&mut self) -> Result<(), String>;
    /// At most `limit` bytes of [`FILE`], or `None` when it has none.
    ///
    /// # Errors
    ///
    /// The file does not open or read.
    fn read(&mut self, limit: usize) -> Result<Option<Vec<u8>>, String>;
    /// Undoes the mount.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn unmount(&mut self) -> Result<(), String>;
}

/// The seed's file, read off the CD, which is unmounted when this returns,
/// whatever it returns.
///
/// # Errors
///
/// `no relay seed (WARDENRELAY): <why>`: no CD, another label, no mount, no
/// file, or a file over 4 KiB; or that the CD did not unmount.
pub fn read(cd: &mut impl Cd) -> Result<String, String> {
    let no = |why: String| format!("no relay seed ({LABEL}): {why}");
    cd.wait().map_err(no)?;
    let label = volume_label(&cd.descriptor().map_err(no)?);
    if label.as_deref() != Some(LABEL) {
        let label =
            label.unwrap_or_else(|| "none: it has no ISO 9660 primary volume descriptor".into());
        return Err(no(format!("the CD's label is {label}")));
    }
    cd.mount()
        .map_err(|e| no(format!("the CD does not mount: {e}")))?;
    // One byte past the limit tells a file over it from one at it.
    let file = cd.read(LIMIT + 1);
    // Unmounted before anything of the file is judged, so that no refusal
    // leaves the CD mounted.
    let unmounted = cd.unmount();
    let file = file.map_err(no)?;
    unmounted.map_err(|e| format!("unmounting the relay seed: {e}"))?;
    match file {
        None => Err(no(format!("the CD holds no {FILE}"))),
        Some(data) if data.len() > LIMIT => Err(no(format!("{FILE} is over 4 KiB"))),
        // A byte that is not UTF-8 becomes U+FFFD, which no key has: its
        // word is refused by the key code.
        Some(data) => Ok(String::from_utf8_lossy(&data).into_owned()),
    }
}

/// The volume identifier of an ISO 9660 primary volume descriptor (ECMA-119
/// 8.4): type 1, `CD001`, version 1, the identifier at bytes 40 to 71, padded
/// with spaces. A byte the console should not print is `?`. `None` for any
/// other descriptor.
#[must_use]
pub fn volume_label(descriptor: &[u8]) -> Option<String> {
    if descriptor.get(0..7) != Some(b"\x01CD001\x01") {
        return None;
    }
    let id = descriptor.get(40..72)?;
    let label: String = id
        .iter()
        .map(|b| {
            if b.is_ascii_graphic() || *b == b' ' {
                char::from(*b)
            } else {
                '?'
            }
        })
        .collect();
    Some(label.trim_end_matches(' ').to_owned())
}

/// The kernel's CD: the first SCSI CD-ROM, `/dev/sr0`, which `hv_storvsc`
/// and `sr_mod` give, mounted at `/seed` while its file is read.
#[cfg(target_os = "linux")]
pub struct Cdrom;

#[cfg(target_os = "linux")]
mod kernel {
    use std::io::{Read as _, Seek as _, SeekFrom};
    use std::time::{Duration, Instant};

    use nix::mount::{MsFlags, mount, umount};

    use super::{Cd, Cdrom, FILE};

    const DEVICE: &str = "/dev/sr0";
    const AT: &str = "/seed";

    impl Cd for Cdrom {
        fn wait(&mut self) -> Result<(), String> {
            let until = Instant::now() + Duration::from_secs(10);
            while std::fs::metadata(DEVICE).is_err() {
                if Instant::now() >= until {
                    return Err("no CD after 10 s".to_owned());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(())
        }

        fn descriptor(&mut self) -> Result<Vec<u8>, String> {
            let mut cd =
                std::fs::File::open(DEVICE).map_err(|e| format!("opening {DEVICE}: {e}"))?;
            let mut descriptor = vec![0; 2048];
            cd.seek(SeekFrom::Start(16 * 2048))
                .and_then(|_| cd.read_exact(&mut descriptor))
                .map_err(|e| format!("reading {DEVICE}: {e}"))?;
            Ok(descriptor)
        }

        fn mount(&mut self) -> Result<(), String> {
            std::fs::create_dir_all(AT).map_err(|e| format!("making {AT}: {e}"))?;
            let flags =
                MsFlags::MS_RDONLY | MsFlags::MS_NOSUID | MsFlags::MS_NODEV | MsFlags::MS_NOEXEC;
            mount(Some(DEVICE), AT, Some("iso9660"), flags, None::<&str>)
                .map_err(|e| std::io::Error::from(e).to_string())
        }

        fn read(&mut self, limit: usize) -> Result<Option<Vec<u8>>, String> {
            let path = format!("{AT}/{FILE}");
            let file = match std::fs::File::open(&path) {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(format!("opening {path}: {e}")),
            };
            let mut data = Vec::new();
            file.take(u64::try_from(limit).unwrap_or(u64::MAX))
                .read_to_end(&mut data)
                .map_err(|e| format!("reading {path}: {e}"))?;
            Ok(Some(data))
        }

        fn unmount(&mut self) -> Result<(), String> {
            umount(AT).map_err(|e| std::io::Error::from(e).to_string())?;
            // An empty directory left behind holds nothing; it is removed
            // for tidiness alone.
            let _ = std::fs::remove_dir(AT);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A CD for [`read`]: the steps taken, and what each gives.
    struct Record {
        steps: Vec<&'static str>,
        there: bool,
        label: &'static [u8],
        mounts: bool,
        file: Option<Vec<u8>>,
    }

    fn cd(file: Option<&[u8]>) -> Record {
        Record {
            steps: Vec::new(),
            there: true,
            label: b"WARDENRELAY",
            mounts: true,
            file: file.map(<[u8]>::to_vec),
        }
    }

    fn descriptor(label: &[u8]) -> Vec<u8> {
        let mut d = vec![0; 2048];
        d[..7].copy_from_slice(b"\x01CD001\x01");
        d[40..72].fill(b' ');
        d[40..40 + label.len()].copy_from_slice(label);
        d
    }

    impl Cd for Record {
        fn wait(&mut self) -> Result<(), String> {
            self.steps.push("wait");
            self.there.then_some(()).ok_or("no CD after 10 s".into())
        }

        fn descriptor(&mut self) -> Result<Vec<u8>, String> {
            self.steps.push("descriptor");
            Ok(descriptor(self.label))
        }

        fn mount(&mut self) -> Result<(), String> {
            self.steps.push("mount");
            self.mounts.then_some(()).ok_or("Invalid argument".into())
        }

        fn read(&mut self, limit: usize) -> Result<Option<Vec<u8>>, String> {
            self.steps.push("read");
            Ok(self
                .file
                .clone()
                .map(|f| f.into_iter().take(limit).collect()))
        }

        fn unmount(&mut self) -> Result<(), String> {
            self.steps.push("unmount");
            Ok(())
        }
    }

    #[test]
    fn the_seed_is_read_and_its_cd_unmounted() {
        let mut cd = cd(Some(b"warden.seed=1\n"));
        assert_eq!(read(&mut cd), Ok("warden.seed=1\n".to_owned()));
        assert_eq!(cd.steps, ["wait", "descriptor", "mount", "read", "unmount"]);
        // At the limit is not over it.
        let mut cd = self::cd(Some(&[b'x'; LIMIT]));
        assert_eq!(read(&mut cd).map(|s| s.len()), Ok(LIMIT));
    }

    /// Every refusal of docs/running.md's, in its words, and the CD is
    /// unmounted after every one that comes once it is mounted: the init
    /// goes on to no link with it mounted, and stops with nothing of it.
    #[test]
    fn a_missing_or_wrong_seed_is_refused_and_never_left_mounted() {
        let no = |why: &str| Err(format!("no relay seed (WARDENRELAY): {why}"));
        let mut absent = cd(None);
        absent.there = false;
        assert_eq!(read(&mut absent), no("no CD after 10 s"));
        assert_eq!(absent.steps, ["wait"]);

        let mut other = cd(None);
        other.label = b"CIDATA";
        assert_eq!(read(&mut other), no("the CD's label is CIDATA"));
        assert_eq!(other.steps, ["wait", "descriptor"]);

        let mut unmountable = cd(None);
        unmountable.mounts = false;
        assert_eq!(
            read(&mut unmountable),
            no("the CD does not mount: Invalid argument")
        );
        assert_eq!(unmountable.steps, ["wait", "descriptor", "mount"]);

        let mounted = ["wait", "descriptor", "mount", "read", "unmount"];
        let mut empty = cd(None);
        assert_eq!(read(&mut empty), no("the CD holds no warden-relay.conf"));
        assert_eq!(empty.steps, mounted);

        let mut long = cd(Some(&[b'x'; LIMIT + 1]));
        assert_eq!(read(&mut long), no("warden-relay.conf is over 4 KiB"));
        assert_eq!(long.steps, mounted);
    }

    #[test]
    fn the_label_is_the_primary_volume_descriptors() {
        assert_eq!(
            volume_label(&descriptor(b"WARDENRELAY")),
            Some(LABEL.into())
        );
        // Its padding is not part of it; a byte that is not printable is
        // not printed.
        assert_eq!(volume_label(&descriptor(b"A B\x1b")), Some("A B?".into()));
        let mut supplementary = descriptor(b"WARDENRELAY");
        supplementary[0] = 2;
        assert_eq!(volume_label(&supplementary), None);
        assert_eq!(volume_label(b"\x01CD001\x01"), None);
        let mut d = descriptor(b"");
        assert_eq!(volume_label(&d), Some(String::new()));
        d[1] = b'X';
        assert_eq!(volume_label(&d), None);
    }
}
