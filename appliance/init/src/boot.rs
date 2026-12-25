//! The boot, in order. Until the firewall stands nothing listens and nothing
//! is forwarded; a step that fails says `init: stopped: <reason>` and ends
//! the VM ([`End`]), so no relay ever starts behind part of a boot.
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

use crate::end::{self, End};
use crate::firewall;
use crate::keys::{self, Given, Source, Upstream};
use crate::lease::{self, Lease};
use crate::links::{self, Links};
use crate::seed;

const BUILD_IF: &str = "eth0";
const NAT_IF: &str = "eth1";
const MODULES: &str = "/lib/modules";
const RELAY: &str = "/sbin/relay";

/// A console line. One that cannot be written is lost: `println!` would
/// panic, and end the machine over it.
fn say(line: &str) {
    let _ = writeln!(std::io::stdout(), "init: {line}");
}

/// Boots, runs the relay as the one child, and ends the VM when it exits:
/// it is not started again, since a relay that exits is never claimable
/// again.
pub fn run() -> ! {
    // How the VM ends is read from the kernel's log as soon as it can be,
    // while its first lines are still in it. A boot that stops before then
    // powers off, as every boot did before a machine with no power-off was
    // known: a reset where power-off works would boot the VM again.
    let (end, outcome) = match mounts().and_then(|()| end::read()) {
        Ok(end) => (
            end,
            boot().and_then(|(address, token)| relay(address, &token)),
        ),
        Err(why) => (End::PowerOff, Err(why)),
    };
    match outcome {
        Ok(status) => say(&format!("relay exited ({})", code(status))),
        Err(why) => say(&format!("stopped: {why}")),
    }
    end.now()
}

/// The kernel's file systems.
fn mounts() -> Result<(), String> {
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
    Ok(())
}

/// Everything before the relay, once the file systems are mounted: the
/// upstream address, and the claim token.
fn boot() -> Result<(Ipv4Addr, String), String> {
    load_modules()?;

    let cmdline = std::fs::read_to_string("/proc/cmdline")
        .map_err(|e| format!("reading the kernel command line: {e}"))?;
    let (given, from) = match keys::source(&cmdline)? {
        Source::CommandLine(given) => (given, ""),
        // Hyper-V's: the seed is read, and its CD unmounted, here, before
        // any link is up (crate::seed).
        Source::Seed => (
            Given::read_seed(&seed::read(&mut seed::Cdrom)?)?,
            " from the relay seed",
        ),
    };
    let names = if given.names.is_empty() {
        "none".to_owned()
    } else {
        given.names.join(" ")
    };
    say(&format!("keys{from}: {names}"));
    let (upstream, token) = given.settle()?;

    nics()?;
    let address = network(&mut Kernel(Links::open()?), upstream)?;
    Ok((address, token))
}

/// What sets the network up: the kernel, or in the tests a record of the
/// steps, since their order is what keeps traffic out and nothing outside the
/// VM sees all of it.
trait Net {
    fn setting(&mut self, path: &str, value: &str) -> Result<(), String>;
    fn up(&mut self, name: &str) -> Result<(), String>;
    /// Waits until the interface, which is up, also sends.
    fn ready(&mut self, name: &str) -> Result<(), String>;
    fn lease(&mut self, name: &str) -> Result<Lease, String>;
    /// Gives the interface its address, and the default route through
    /// `lease`'s router.
    fn address(&mut self, name: &str, lease: &Lease) -> Result<(), String>;
    fn firewall(&mut self) -> Result<(), String>;
    /// Sends one datagram from `lease`'s address to its router, on the
    /// interface, which has them both.
    fn announce(&mut self, name: &str, lease: &Lease) -> Result<(), String>;
}

struct Kernel(Links);

impl Net for Kernel {
    fn setting(&mut self, path: &str, value: &str) -> Result<(), String> {
        std::fs::write(path, value).map_err(|e| format!("writing {path}: {e}"))
    }

    fn up(&mut self, name: &str) -> Result<(), String> {
        self.0.up(link(name)?, name)
    }

    fn ready(&mut self, name: &str) -> Result<(), String> {
        links::ready(name)
    }

    fn lease(&mut self, name: &str) -> Result<Lease, String> {
        lease::take(name, links::mac(name)?)
    }

    fn address(&mut self, name: &str, lease: &Lease) -> Result<(), String> {
        let index = link(name)?;
        self.0.address(index, name, lease.address, lease.prefix)?;
        self.0.default_route(index, lease.router)
    }

    fn firewall(&mut self) -> Result<(), String> {
        firewall::set(BUILD_IF, NAT_IF).map_err(|e| format!("firewall: {e}"))
    }

    fn announce(&mut self, name: &str, lease: &Lease) -> Result<(), String> {
        links::announce(name, lease.address, lease.router)
    }
}

/// Brings the links up and the firewall in force, in the order that lets
/// nothing past it, and gives the upstream address.
fn network(net: &mut impl Net, upstream: Upstream) -> Result<Ipv4Addr, String> {
    // Every rule is IPv4. IPv6 goes off before a link is up, so that none of
    // it is ever sent or taken.
    for which in ["all", "default"] {
        net.setting(
            &format!("/proc/sys/net/ipv6/conf/{which}/disable_ipv6"),
            "1",
        )?;
    }
    net.up("lo")?;
    net.up(BUILD_IF)?;
    say(&format!(
        "build-if={BUILD_IF} up, with no address: the claim's build_link gives it"
    ));
    net.up(NAT_IF)?;
    // The lease comes before the firewall, whose last rule drops new
    // upstream traffic, the DHCP server's answer included.
    let leased = matches!(upstream, Upstream::Dhcp);
    let (how, given) = match upstream {
        Upstream::Static {
            address,
            prefix,
            gateway,
        } => (
            "static",
            Lease {
                address,
                prefix,
                router: gateway,
            },
        ),
        // A static address waits for the link only to announce itself,
        // below, and a link that is late does not stop the boot.
        Upstream::Dhcp => {
            net.ready(NAT_IF)?;
            ("dhcp", net.lease(NAT_IF)?)
        }
    };
    net.address(NAT_IF, &given)?;
    say(&format!("nat-if={NAT_IF} {} ({how})", given.address));

    say("firewall: nf_tables");
    net.firewall()?;
    say("firewall set");
    // The host learns the upstream address only from a frame sent from it.
    // With none, its first connection to the claim port waits for the
    // host's neighbour resolution, which Hyper-V's switch answers only after
    // about a minute. One datagram to the router makes the kernel resolve
    // the router, and that request carries the address. Behind the firewall,
    // so that what comes back is held to its rules. A boot that cannot send
    // it goes on: the host still learns the address, later.
    // The DHCP lease waited for the link already.
    let ready = if leased { Ok(()) } else { net.ready(NAT_IF) };
    match ready.and_then(|()| net.announce(NAT_IF, &given)) {
        Ok(()) => say(&format!(
            "nat-if={NAT_IF} announced to its gateway {}",
            given.router
        )),
        Err(why) => say(&format!("nat-if={NAT_IF} not announced: {why}")),
    }
    // Only behind the firewall.
    net.setting("/proc/sys/net/ipv4/ip_forward", "1")?;
    Ok(given.address)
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

fn link(name: &str) -> Result<u32, String> {
    links::index(name).ok_or_else(|| format!("no interface {name}"))
}

/// Waits until the kernel has the two NICs.
fn nics() -> Result<(), String> {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if links::index(BUILD_IF).is_some() && links::index(NAT_IF).is_some() {
            return Ok(());
        }
        if Instant::now() >= until {
            return Err(format!(
                "no {BUILD_IF} and {NAT_IF} after 10 s: the VM needs two NICs, the build link's first"
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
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

    /// The steps taken, and whether the kernel refuses the firewall, the
    /// announcement, and whether the upstream link never sends.
    #[derive(Default)]
    struct Record {
        steps: Vec<String>,
        refuses: bool,
        mute: bool,
        dark: bool,
    }

    impl Record {
        fn step(&mut self, step: String) {
            self.steps.push(step);
        }
    }

    impl Net for Record {
        fn setting(&mut self, path: &str, value: &str) -> Result<(), String> {
            self.step(format!("{path} {value}"));
            Ok(())
        }

        fn up(&mut self, name: &str) -> Result<(), String> {
            self.step(format!("{name} up"));
            Ok(())
        }

        fn ready(&mut self, name: &str) -> Result<(), String> {
            self.step(format!("{name} ready"));
            if self.dark {
                return Err("no carrier".into());
            }
            Ok(())
        }

        fn lease(&mut self, name: &str) -> Result<Lease, String> {
            self.step(format!("{name} lease"));
            Ok(Lease {
                address: Ipv4Addr::new(10, 0, 2, 15),
                prefix: 24,
                router: Ipv4Addr::new(10, 0, 2, 2),
            })
        }

        fn address(&mut self, name: &str, lease: &Lease) -> Result<(), String> {
            let Lease {
                address,
                prefix,
                router,
            } = lease;
            self.step(format!("{name} {address}/{prefix} via {router}"));
            Ok(())
        }

        fn firewall(&mut self) -> Result<(), String> {
            self.step("firewall".into());
            if self.refuses {
                return Err("refused".into());
            }
            Ok(())
        }

        fn announce(&mut self, name: &str, lease: &Lease) -> Result<(), String> {
            self.step(format!("{name} from {} to {}", lease.address, lease.router));
            if self.mute {
                return Err("unsent".into());
            }
            Ok(())
        }
    }

    /// No IPv6 before a link is up, since no rule is of it; the lease once the
    /// link sends, or its first DISCOVER can be lost, and before the firewall,
    /// which would drop it; the announcement once the address and its route
    /// are set, behind the firewall; and no forwarding but behind the
    /// firewall, so none when the kernel refuses it.
    #[test]
    fn the_network_comes_up_in_the_order_that_lets_nothing_past() {
        let order = [
            "/proc/sys/net/ipv6/conf/all/disable_ipv6 1",
            "/proc/sys/net/ipv6/conf/default/disable_ipv6 1",
            "lo up",
            "eth0 up",
            "eth1 up",
            "eth1 ready",
            "eth1 lease",
            "eth1 10.0.2.15/24 via 10.0.2.2",
            "firewall",
            "eth1 from 10.0.2.15 to 10.0.2.2",
            "/proc/sys/net/ipv4/ip_forward 1",
        ];
        let mut net = Record::default();
        let address = network(&mut net, Upstream::Dhcp).unwrap();
        assert_eq!(address, Ipv4Addr::new(10, 0, 2, 15));
        assert_eq!(net.steps, order);

        let mut net = Record {
            refuses: true,
            ..Record::default()
        };
        assert_eq!(network(&mut net, Upstream::Dhcp).unwrap_err(), "refused");
        assert_eq!(net.steps, order[..9]);
    }

    const STATIC: Upstream = Upstream::Static {
        address: Ipv4Addr::new(192, 0, 2, 5),
        prefix: 24,
        gateway: Ipv4Addr::new(192, 0, 2, 1),
    };

    /// A static address has no lease to wait for the link, so the
    /// announcement waits for it: a frame sent before it sends is lost.
    #[test]
    fn a_static_address_is_announced_once_its_link_sends() {
        let mut net = Record::default();
        let address = network(&mut net, STATIC).unwrap();
        assert_eq!(address, Ipv4Addr::new(192, 0, 2, 5));
        assert_eq!(
            net.steps[4..],
            [
                "eth1 up",
                "eth1 192.0.2.5/24 via 192.0.2.1",
                "firewall",
                "eth1 ready",
                "eth1 from 192.0.2.5 to 192.0.2.1",
                "/proc/sys/net/ipv4/ip_forward 1",
            ]
        );
    }

    /// The host learns the address later without it, so a boot that cannot
    /// announce it goes on to the relay.
    #[test]
    fn an_announcement_that_fails_does_not_stop_the_boot() {
        let mut net = Record {
            mute: true,
            ..Record::default()
        };
        assert_eq!(
            network(&mut net, STATIC).unwrap(),
            Ipv4Addr::new(192, 0, 2, 5)
        );
        assert_eq!(
            net.steps.last().map(String::as_str),
            Some("/proc/sys/net/ipv4/ip_forward 1")
        );
    }

    /// A static address needs no link to be set, so a link that never sends
    /// is reported and the boot goes on to the relay, with nothing announced:
    /// the host learns the address once the link sends.
    #[test]
    fn a_static_link_that_never_sends_does_not_stop_the_boot() {
        let mut net = Record {
            dark: true,
            ..Record::default()
        };
        assert_eq!(
            network(&mut net, STATIC).unwrap(),
            Ipv4Addr::new(192, 0, 2, 5)
        );
        assert_eq!(
            net.steps[7..],
            ["eth1 ready", "/proc/sys/net/ipv4/ip_forward 1"]
        );
    }

    #[test]
    fn a_status_is_a_shells() {
        // A wait status: the exit code is its second byte, a signal its first.
        assert_eq!(code(ExitStatus::from_raw(1 << 8)), 1);
        assert_eq!(code(ExitStatus::from_raw(9)), 137);
    }
}
