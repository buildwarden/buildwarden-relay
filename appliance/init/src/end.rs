//! How the VM ends: by powering off where the kernel can, and by a reset
//! where it cannot (docs/running.md, "The appliance").
//!
//! A machine with no power-off, Firecracker's, halts on a power-off and stays
//! up, so whoever launched it never sees the relay end; a reset ends it. A
//! machine that can power off resets into a new boot, Hyper-V's, which would
//! offer the claim again with the same token: there the VM powers off. Which
//! of the two the kernel has is what its own log says at boot, not a guess at
//! the hypervisor: the kernel does not expose it anywhere else.

use std::io::{ErrorKind, Read as _};
use std::os::unix::fs::OpenOptionsExt as _;

use nix::fcntl::OFlag;
use nix::sys::reboot::{RebootMode, reboot};

const LOG: &str = "/dev/kmsg";

/// How the VM ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    PowerOff,
    /// A reset, for a machine with no power-off: a launcher ends the VM on it.
    Restart,
}

impl End {
    /// Ends the VM. Neither returns once the kernel takes it; the loop is
    /// for one that refuses.
    pub fn now(self) -> ! {
        let _ = reboot(match self {
            Self::PowerOff => RebootMode::RB_POWER_OFF,
            Self::Restart => RebootMode::RB_AUTOBOOT,
        });
        // PID 1 may not return.
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }

    /// The end the kernel's messages so far give: a power-off when one of
    /// them says the kernel has one, and a reset otherwise.
    fn of<'a>(messages: impl IntoIterator<Item = &'a str>) -> Self {
        if messages.into_iter().any(powers_off) {
            Self::PowerOff
        } else {
            Self::Restart
        }
    }
}

/// Whether a kernel message is the one that says the kernel registered a
/// power-off, on either architecture:
///
/// - `x86_64`'s is ACPI's S5 state, which the kernel lists among the sleep
///   states it supports (drivers/acpi/sleep.c) only when it can enter it.
///   Firecracker's ACPI tables give none, and with no ACPI there is no line;
/// - aarch64's is PSCI from version 0.2, whose `SYSTEM_OFF` the kernel
///   powers off by (drivers/firmware/psci/psci.c). Version 0.1, which has
///   none, is never reported as detected.
fn powers_off(message: &str) -> bool {
    if let Some(states) = message
        .strip_prefix("ACPI: PM: (supports")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        return states.split_whitespace().any(|state| state == "S5");
    }
    message.starts_with("psci: PSCIv") && message.ends_with(" detected in firmware.")
}

/// The text of one record of the kernel's log, as `/dev/kmsg` gives it:
/// `<level>,<sequence>,<time>,<flags>;<text>`, then lines of its dictionary,
/// each indented.
fn text(record: &str) -> Option<&str> {
    let (_, text) = record.split_once(';')?;
    text.lines().next()
}

/// Reads the kernel's log as it stands, once and early in the boot: the
/// lines that tell are among its first, and a log that runs long overwrites
/// its first records. One that has lost any is refused, since the line that
/// says the kernel can power off may be among them, and a reset there would
/// boot the VM again.
pub fn read() -> Result<End, String> {
    let fails = |e: std::io::Error| format!("reading the kernel's log, {LOG}: {e}");
    let mut log = std::fs::File::options()
        .read(true)
        // Each read gives one record, and at the end says so at once.
        .custom_flags(OFlag::O_NONBLOCK.bits())
        .open(LOG)
        .map_err(fails)?;
    // A record is at most about 1 KiB; a buffer smaller than one is refused.
    let mut buf = vec![0; 8192];
    let mut texts = Vec::new();
    loop {
        match log.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if let Some(text) = text(&String::from_utf8_lossy(&buf[..n])) {
                    texts.push(text.to_owned());
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == ErrorKind::BrokenPipe => {
                return Err(format!(
                    "reading the kernel's log, {LOG}: its first records are overwritten, so whether the machine can power off is not known"
                ));
            }
            Err(e) => return Err(fails(e)),
        }
    }
    Ok(End::of(texts.iter().map(String::as_str)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_is_its_text_without_its_dictionary() {
        assert_eq!(
            text("6,183,1008007,-;ACPI: PM: (supports S0 S3 S5)\n"),
            Some("ACPI: PM: (supports S0 S3 S5)")
        );
        assert_eq!(
            text("6,300,2000000,-;virtio_net virtio0 eth0: renamed\n SUBSYSTEM=virtio\n"),
            Some("virtio_net virtio0 eth0: renamed")
        );
        assert_eq!(text("no prefix"), None);
    }

    /// The lines are the kernel's own, as qemu's q35 and virt machines and
    /// Firecracker's give them: a reset only where none says power-off.
    #[test]
    fn only_a_kernel_that_reports_a_power_off_powers_off() {
        assert_eq!(End::of(["ACPI: PM: (supports S0 S3 S5)"]), End::PowerOff);
        assert_eq!(End::of(["ACPI: PM: (supports S0 S5)"]), End::PowerOff);
        assert_eq!(
            End::of([
                "psci: probing for conduit method from DT.",
                "psci: PSCIv1.1 detected in firmware."
            ]),
            End::PowerOff
        );
        // ACPI with no S5, as Firecracker's tables give; no ACPI at all
        // (acpi=off); and a log with neither line.
        assert_eq!(End::of(["ACPI: PM: (supports S0)"]), End::Restart);
        assert_eq!(End::of(["ACPI: Interpreter disabled."]), End::Restart);
        assert_eq!(End::of([]), End::Restart);
        // S5 only as the state: not a prefix of another, nor in another line.
        assert_eq!(End::of(["ACPI: PM: (supports S0 S50)"]), End::Restart);
        assert_eq!(End::of(["ACPI: \\_S5_ evaluated"]), End::Restart);
    }
}
