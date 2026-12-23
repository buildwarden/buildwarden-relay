//! The minimal relay VM's init: the machine's first process, and with the
//! relay its only one. There is no shell and no other program in the image.
//!
//! It does what the appliance's init script does, in the same order and
//! with the same console lines: mounts the kernel's file systems, loads the
//! kernel modules the image holds, reads the boot keys, brings up the two
//! links, sets the firewall, and runs the relay as its one child. When the
//! relay exits it logs the status and powers the machine off. A boot that
//! cannot go on says `init: stopped: <reason>` and powers off: no relay
//! starts.
//!
//! NICs, in the order the hypervisor gives them: `eth0` the build link,
//! brought up with no address (the claim's `build_link` gives it), and
//! `eth1` the upstream link, addressed by the boot keys.
//!
//! Boot keys, words of the kernel command line: `warden.net=static`,
//! `warden.nat_ip=`, `warden.nat_prefix=`, `warden.nat_gw=` and
//! `warden.claim_token=`. No other `warden.` word is taken. DHCP on the
//! upstream link, which the appliance has, is not in this prototype.

mod firewall;
mod links;
mod netlink;

use std::net::Ipv4Addr;
use std::process::Command;
use std::time::Duration;

use rustix::mount::{MountFlags, mount};
use rustix::system::{RebootCommand, reboot};

const BUILD_IF: &str = "eth0";
const NAT_IF: &str = "eth1";
const MODULES: &str = "/lib/modules";
const RELAY: &str = "/sbin/relay";

fn say(line: &str) {
    println!("init: {line}");
}

/// Ends the boot with a console line, and powers the machine off.
fn stop(why: &str) -> ! {
    say(&format!("stopped: {why}"));
    power_off()
}

fn power_off() -> ! {
    let _ = reboot(RebootCommand::PowerOff);
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

/// Loads the image's modules, in the order the build wrote: each after the
/// ones it needs.
fn load_modules() -> Result<usize, String> {
    let order = std::fs::read_to_string(format!("{MODULES}/load-order"))
        .map_err(|e| format!("reading the modules' load order: {e}"))?;
    let mut loaded = 0;
    for module in order.lines().filter(|l| !l.is_empty()) {
        let file = std::fs::File::open(format!("{MODULES}/{module}"))
            .map_err(|e| format!("opening {module}: {e}"))?;
        match rustix::system::finit_module(&file, c"", 0) {
            Ok(()) => loaded += 1,
            // Built into this kernel, or loaded by an earlier line.
            Err(rustix::io::Errno::EXIST) => {}
            Err(e) => return Err(format!("loading {module}: {e}")),
        }
    }
    Ok(loaded)
}

/// The boot keys.
struct Keys {
    address: Ipv4Addr,
    prefix: u8,
    gateway: Ipv4Addr,
    token: String,
}

/// RFC 6750 b64token: one or more of `A-Z a-z 0-9 - . _ ~ + /`, then any
/// number of `=`.
fn is_token(value: &str) -> bool {
    let body = value.trim_end_matches('=');
    !body.is_empty()
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
}

fn keys(cmdline: &str) -> Result<Keys, String> {
    let (mut net, mut address, mut prefix, mut gateway, mut token) = (None, None, None, None, None);
    let mut seen = Vec::new();
    for word in cmdline.split_ascii_whitespace() {
        let Some((key, value)) = word.split_once('=') else {
            if word.starts_with("warden.") {
                return Err(format!("{word} is not a boot key"));
            }
            continue;
        };
        let quad = || {
            value
                .parse::<Ipv4Addr>()
                .map_err(|_| format!("{key}={value} is not a dotted quad"))
        };
        match key {
            "warden.net" => net = Some(value.to_owned()),
            "warden.nat_ip" => address = Some(quad()?),
            "warden.nat_prefix" => {
                prefix = Some(
                    value
                        .parse::<u8>()
                        .ok()
                        .filter(|p| (1..=30).contains(p) && !value.starts_with('0'))
                        .ok_or_else(|| format!("warden.nat_prefix={value}: want 1 to 30"))?,
                );
            }
            "warden.nat_gw" => gateway = Some(quad()?),
            "warden.claim_token" => {
                if !is_token(value) {
                    return Err(
                        "warden.claim_token is not made of RFC 6750 b64token characters".to_owned(),
                    );
                }
                token = Some(value.to_owned());
            }
            "warden.dns" => {
                return Err(
                    "warden.dns is not a boot key: send the relay's resolvers as upstream_dns in the claim"
                        .to_owned(),
                );
            }
            key if key.starts_with("warden.") => return Err(format!("{key} is not a boot key")),
            _ => continue,
        }
        seen.push(key);
    }
    say(&format!(
        "keys: {}",
        if seen.is_empty() { "none".to_owned() } else { seen.join(" ") }
    ));
    let token =
        token.ok_or("warden.claim_token is missing: the relay requires a claim token")?;
    match net.as_deref() {
        Some("static") => {}
        Some("dhcp") | None => {
            return Err("warden.net=dhcp is not in this prototype: give warden.net=static".to_owned());
        }
        Some(other) => return Err(format!("warden.net={other}: want dhcp or static")),
    }
    match (address, prefix, gateway) {
        (Some(address), Some(prefix), Some(gateway)) => Ok(Keys {
            address,
            prefix,
            gateway,
            token,
        }),
        _ => Err(
            "warden.net=static needs warden.nat_ip, warden.nat_prefix and warden.nat_gw".to_owned(),
        ),
    }
}

fn write(path: &str, value: &str) -> Result<(), String> {
    std::fs::write(path, value).map_err(|e| format!("writing {path}: {e}"))
}

fn boot() -> Result<(Keys, ()), String> {
    for (source, target, kind) in [
        ("devtmpfs", "/dev", "devtmpfs"),
        ("proc", "/proc", "proc"),
        ("sysfs", "/sys", "sysfs"),
    ] {
        match mount(source, target, kind, MountFlags::empty(), None) {
            // The kernel mounts /dev itself when it is built to.
            Ok(()) | Err(rustix::io::Errno::BUSY) => {}
            Err(e) => return Err(format!("mounting {target}: {e}")),
        }
    }
    let loaded = load_modules()?;
    say(&format!("modules: {loaded} loaded"));
    let cmdline = std::fs::read_to_string("/proc/cmdline")
        .map_err(|e| format!("reading the command line: {e}"))?;
    let keys = keys(&cmdline)?;

    // Wait for both NICs.
    let mut tries = 0;
    let (build, nat) = loop {
        if let (Some(build), Some(nat)) = (links::index(BUILD_IF), links::index(NAT_IF)) {
            break (build, nat);
        }
        tries += 1;
        if tries > 1000 {
            return Err(format!(
                "no {BUILD_IF} and {NAT_IF} after 10 s: the VM needs two NICs, the build link's first"
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let lo = links::index("lo").ok_or("no loopback interface")?;
    let mut links = links::Links::open()?;
    links.up(lo, "lo")?;
    // The build link: up only. The relay addresses it from the claim.
    links.up(build, BUILD_IF)?;
    say(&format!(
        "build-if={BUILD_IF} up, with no address: the claim's build_link gives it"
    ));
    links.up(nat, NAT_IF)?;
    links.address(nat, NAT_IF, keys.address, keys.prefix)?;
    links.default_route(nat, keys.gateway)?;
    say(&format!("nat-if={NAT_IF} {} (static)", keys.address));

    // All rules are IPv4; IPv6 is off, so that nothing goes round them.
    write("/proc/sys/net/ipv6/conf/all/disable_ipv6", "1")?;
    write("/proc/sys/net/ipv6/conf/default/disable_ipv6", "1")?;
    write("/proc/sys/net/ipv4/ip_forward", "1")?;
    firewall::set(BUILD_IF, NAT_IF).map_err(|e| format!("firewall: {e}"))?;
    say("firewall set: nf_tables");
    Ok((keys, ()))
}

fn main() {
    let (keys, ()) = boot().unwrap_or_else(|why| stop(&why));
    // The relay, the one child. Its log, on its standard error, is the
    // console. It is not started again: a relay that exits is never
    // claimable again.
    let status = Command::new(RELAY)
        .arg("--mode=vm")
        .arg(format!("--claim-addr={}:8301", keys.address))
        .arg(format!("--build-if={BUILD_IF}"))
        .env_clear()
        .env("WARDEN_CLAIM_TOKEN", &keys.token)
        .status();
    match status {
        Ok(status) => say(&format!(
            "relay exited ({})",
            status.code().map_or_else(|| status.to_string(), |c| c.to_string())
        )),
        Err(e) => say(&format!("stopped: cannot run {RELAY}: {e}")),
    }
    power_off()
}
