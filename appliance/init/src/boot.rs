//! The boot, in order. Until the firewall stands nothing listens and nothing
//! is forwarded; a step that fails says `init: stopped: <reason>` and powers
//! the VM off, so no relay ever starts behind part of a boot.
//!
//! NICs, in the order the hypervisor gives them: `eth0` the build link,
//! brought up with no address, which the relay takes from the claim's
//! `build_link` (relay-claim CLAIM-37); `eth1` the upstream link, addressed
//! by the boot keys.
//!
//! The relay starts no process, so it is the one child to wait for. The
//! kernel gives PID 1 no signal it has no handler for, and there is none: a
//! VM is stopped from outside.

use std::io::Write as _;
use std::net::Ipv4Addr;
use std::os::unix::process::ExitStatusExt as _;
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::kmod::{ModuleInitFlags, finit_module};
use nix::mount::{MsFlags, mount};
use nix::sys::reboot::{RebootMode, reboot};

use crate::keys::{Given, Upstream};
use crate::links::{self, Links};
use crate::{firewall, lease};

const BUILD_IF: &str = "eth0";
const NAT_IF: &str = "eth1";
const MODULES: &str = "/lib/modules";
const RELAY: &str = "/sbin/relay";

/// A console line. One that cannot be written is lost: `println!` would
/// panic, and end the machine over it.
fn say(line: &str) {
    let _ = writeln!(std::io::stdout(), "init: {line}");
}

/// Boots, runs the relay as the one child, and powers the VM off when it
/// exits: it is not started again, since a relay that exits is never
/// claimable again.
pub fn run() -> ! {
    match boot().and_then(|(address, token)| relay(address, &token)) {
        Ok(status) => say(&format!("relay exited ({})", code(status))),
        Err(why) => say(&format!("stopped: {why}")),
    }
    let _ = reboot(RebootMode::RB_POWER_OFF);
    // PID 1 may not return.
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

/// Everything before the relay: the upstream address, and the claim token.
fn boot() -> Result<(Ipv4Addr, String), String> {
    for (kind, target) in [("devtmpfs", "/dev"), ("proc", "/proc"), ("sysfs", "/sys")] {
        match mount(
            Some(kind),
            target,
            Some(kind),
            MsFlags::empty(),
            None::<&str>,
        ) {
            // A kernel may mount /dev itself.
            Ok(()) | Err(Errno::EBUSY) => {}
            Err(e) => return Err(format!("mounting {target}: {}", text(e))),
        }
    }
    load_modules()?;

    let cmdline = std::fs::read_to_string("/proc/cmdline")
        .map_err(|e| format!("reading the kernel command line: {e}"))?;
    let given = Given::read(&cmdline)?;
    let names = if given.names.is_empty() {
        "none".to_owned()
    } else {
        given.names.join(" ")
    };
    say(&format!("keys: {names}"));
    let (upstream, token) = given.settle()?;

    let (build, nat) = nics()?;
    // Every rule is IPv4. IPv6 goes off before a link is up, so that none of
    // it is ever sent or taken.
    for which in ["all", "default"] {
        write(
            &format!("/proc/sys/net/ipv6/conf/{which}/disable_ipv6"),
            "1",
        )?;
    }
    let mut links = Links::open()?;
    links.up(links::index("lo").ok_or("no loopback interface")?, "lo")?;
    links.up(build, BUILD_IF)?;
    say(&format!(
        "build-if={BUILD_IF} up, with no address: the claim's build_link gives it"
    ));
    links.up(nat, NAT_IF)?;
    // The lease comes before the firewall, whose last rule drops new
    // upstream traffic, the DHCP server's answer included.
    let (how, address, prefix, gateway) = match upstream {
        Upstream::Static {
            address,
            prefix,
            gateway,
        } => ("static", address, prefix, gateway),
        Upstream::Dhcp => {
            let lease = lease::take(NAT_IF, links::mac(NAT_IF)?)?;
            ("dhcp", lease.address, lease.prefix, lease.router)
        }
    };
    links.address(nat, NAT_IF, address, prefix)?;
    links.default_route(nat, gateway)?;
    say(&format!("nat-if={NAT_IF} {address} ({how})"));

    say("firewall: nf_tables");
    firewall::set(BUILD_IF, NAT_IF).map_err(|e| format!("firewall: {e}"))?;
    say("firewall set");
    // Only behind the firewall.
    write("/proc/sys/net/ipv4/ip_forward", "1")?;
    Ok((address, token))
}

/// Loads the image's modules in the order the build wrote, each after the
/// ones it needs. A module whose hardware is absent loads and does nothing.
fn load_modules() -> Result<(), String> {
    let order = std::fs::read_to_string(format!("{MODULES}/load-order"))
        .map_err(|e| format!("reading the modules' load order: {e}"))?;
    for file in order.lines() {
        let module = file.trim_end_matches(".ko");
        let image = std::fs::File::open(format!("{MODULES}/{file}"))
            .map_err(|e| format!("loading {module}: {e}"))?;
        match finit_module(&image, c"", ModuleInitFlags::empty()) {
            Ok(()) | Err(Errno::EEXIST) => {}
            Err(e) => return Err(format!("loading {module}: {}", text(e))),
        }
    }
    Ok(())
}

/// The two NICs' indices, once the kernel has both.
fn nics() -> Result<(u32, u32), String> {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if let (Some(build), Some(nat)) = (links::index(BUILD_IF), links::index(NAT_IF)) {
            return Ok((build, nat));
        }
        if Instant::now() >= until {
            return Err(format!(
                "no {BUILD_IF} and {NAT_IF} after 10 s: the VM needs two NICs, the build link's first"
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn write(path: &str, value: &str) -> Result<(), String> {
    std::fs::write(path, value).map_err(|e| format!("writing {path}: {e}"))
}

/// An error number in the words `std` gives it.
fn text(e: Errno) -> std::io::Error {
    e.into()
}

/// Runs the relay, with the claim token and no other environment. Its log,
/// on its standard error, is the console.
fn relay(address: Ipv4Addr, token: &str) -> Result<ExitStatus, String> {
    Command::new(RELAY)
        .arg("--mode=vm")
        .arg(format!("--claim-addr={address}:8301"))
        .arg(format!("--build-if={BUILD_IF}"))
        .env_clear()
        .env("WARDEN_CLAIM_TOKEN", token)
        .status()
        .map_err(|e| format!("cannot run {RELAY}: {e}"))
}

/// A child's status as a shell gives it: 128 and the signal for one that
/// ended by a signal.
fn code(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_is_a_shells() {
        // A wait status: the exit code is its second byte, a signal its first.
        assert_eq!(code(ExitStatus::from_raw(1 << 8)), 1);
        assert_eq!(code(ExitStatus::from_raw(9)), 137);
    }
}
