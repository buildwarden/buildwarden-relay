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

/// The sequence number of one record of the kernel's log: the second field
/// of its prefix (`<level>,<sequence>,...;`). The kernel numbers its records
/// from 0 at boot.
fn sequence(record: &str) -> Option<u64> {
    let (prefix, _) = record.split_once(';')?;
    prefix.split(',').nth(1)?.parse().ok()
}

/// The end the kernel's log gives, from its records in the order read, or
/// why it gives none: a log whose first record read is not the boot's first,
/// sequence 0, has lost its first records. `/dev/kmsg` starts a new reader
/// at the oldest record it still holds, and says nothing of the ones the
/// ring buffer overwrote before it opened; the line that says the kernel can
/// power off may be among them, and a reset there would boot the VM again.
fn end_of(records: &[String]) -> Result<End, String> {
    match records.first().map(|first| sequence(first)) {
        Some(Some(0)) => {}
        Some(Some(n)) => {
            return Err(format!(
                "reading the kernel's log, {LOG}: its first records are overwritten (it starts at record {n}), so whether the machine can power off is not known"
            ));
        }
        Some(None) => {
            return Err(format!(
                "reading the kernel's log, {LOG}: its first record has no sequence number, so whether the machine can power off is not known"
            ));
        }
        None => {
            return Err(format!(
                "reading the kernel's log, {LOG}: it holds no record, so whether the machine can power off is not known"
            ));
        }
    }
    Ok(End::of(records.iter().filter_map(|record| text(record))))
}

/// Reads the kernel's log as it stands, once and early in the boot: the
/// lines that tell are among its first, and a log that runs long overwrites
/// its first records. One that has lost any is refused ([`end_of`]), both
/// before it opens and while it reads.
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
    let mut records = Vec::new();
    loop {
        match log.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => records.push(String::from_utf8_lossy(&buf[..n]).into_owned()),
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            // Records overwritten while it reads: the kernel says so only here.
            Err(e) if e.kind() == ErrorKind::BrokenPipe => {
                return Err(format!(
                    "reading the kernel's log, {LOG}: its first records are overwritten, so whether the machine can power off is not known"
                ));
            }
            Err(e) => return Err(fails(e)),
        }
    }
    end_of(&records)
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

    #[test]
    fn a_record_s_sequence_is_the_second_field_of_its_prefix() {
        assert_eq!(sequence("6,0,0,-;Linux version 6.12\n"), Some(0));
        assert_eq!(
            sequence("6,183,1008007,-;ACPI: PM: (supports S0 S5)\n"),
            Some(183)
        );
        // A comma in the text is not the prefix's.
        assert_eq!(sequence("6,7,9,-;a, b, c\n"), Some(7));
        assert_eq!(sequence("6,x,9,-;text\n"), None);
        assert_eq!(sequence("6;text\n"), None);
        assert_eq!(sequence("no prefix"), None);
    }

    /// f1: `/dev/kmsg` opens at the oldest record it still holds, with no
    /// error for the ones overwritten before. A log that does not start at
    /// record 0 is refused, even when what it still holds says reset: the
    /// S5 or PSCI line may be among the lost.
    #[test]
    fn a_log_that_has_lost_its_first_records_is_refused() {
        let log = |records: &[&str]| records.iter().map(|r| (*r).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            end_of(&log(&[
                "6,0,0,-;Linux version\n",
                "6,1,5,-;ACPI: PM: (supports S0 S5)\n"
            ])),
            Ok(End::PowerOff)
        );
        assert_eq!(
            end_of(&log(&[
                "6,0,0,-;Linux version\n",
                "6,1,5,-;ACPI: Interpreter disabled.\n"
            ])),
            Ok(End::Restart)
        );
        let refused = end_of(&log(&["6,412,9000,-;virtio_net virtio0 eth0: renamed\n"]));
        assert!(refused.is_err_and(|why| why.contains("starts at record 412")));
        assert!(end_of(&log(&["6,x,0,-;Linux version\n"])).is_err());
        assert!(end_of(&[]).is_err());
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
