//! `cargo xtask appliance check-vz`: holds aarch64's appliance to its
//! manifest, boots it under Apple's Virtualization framework (VZ) with its
//! upstream NIC on VZ's NAT, and requires what the vz driver will rely on and
//! the conformance target, both of whose NICs are sockets, does not see: a
//! lease from the NAT by DHCP, and an answer on the claim port over the Mac's
//! own network, from this process.
//!
//! The VM's program is the conformance harness's runner, which `conformance
//! build` puts at [`VZRUN`]. It runs on a Mac with Apple silicon,
//! unprivileged, and skips nothing: what it cannot reach is a failure.

use std::ffi::OsString;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::check::{Vm, ask, token_word};
use super::{dir, sha256, verify};
use crate::Result;
use crate::conformance::VZRUN;

const ARCH: &str = "aarch64";

/// How long the claim port has to answer once the VM has its lease: the relay
/// listens within a second of it.
const LIMIT: Duration = Duration::from_secs(40);

/// The claim port of the appliance (docs/running.md, "The appliance").
const CLAIM_PORT: u16 = 8301;

pub fn run(root: &Path) -> Result {
    let runner = root.join(VZRUN);
    if let Some(why) = refusal(
        std::env::consts::OS,
        std::env::consts::ARCH,
        runner.exists(),
    ) {
        return Err(why);
    }
    let dir = dir(root, ARCH);
    let sum = verify(&dir, ARCH, sha256)?;
    println!(
        "appliance check-vz: ok: the files are the ones manifest.json describes; its sha256 is {sum}"
    );

    // The other end stays open, and unread, for as long as the VM runs.
    let (build_link, _unread) = silent_link()?;
    let vm = Vm::start(
        Command::new(&runner)
            .args(arguments(&dir))
            .stdin(build_link),
    )?;
    let address = vm.awaits("init: nat-if=eth1 <address> (dhcp)", lease)?;
    println!("appliance check-vz: ok: a DHCP lease from VZ's NAT: {address}");
    let status = answer(&vm, address)?;
    println!("appliance check-vz: ok: `{status}` on the claim port, {address}:{CLAIM_PORT}");
    Ok(())
}

/// Why this host cannot run the check, if it cannot.
fn refusal(os: &str, arch: &str, runner: bool) -> Option<String> {
    if (os, arch) != ("macos", ARCH) {
        return Some("appliance check-vz boots the appliance under Apple's Virtualization framework: run it on a Mac with Apple silicon".into());
    }
    (!runner).then(|| format!("{VZRUN} is not built: run cargo xtask conformance build first"))
}

/// The runner's arguments: the appliance in `dir`, its build link the socket
/// that is the runner's standard input and its upstream link VZ's NAT.
fn arguments(dir: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["--kernel".into(), dir.join("vmlinuz").into()];
    args.extend(["--initrd".into(), dir.join("initramfs").into()]);
    let line = format!(
        "console=hvc0 quiet panic=-1 warden.net=dhcp {}",
        token_word()
    );
    args.extend(
        [
            "--append",
            &line,
            "--memory-mib",
            "512",
            "--nic",
            "fd:0:52:54:00:62:77:01",
            "--nic",
            "nat:52:54:00:62:77:02",
        ]
        .map(OsString::from),
    );
    args
}

/// A build link with nothing on it: a datagram socket, and its other end. It
/// is given as standard input, the one stream the runner has no other use
/// for, since passing it as any other descriptor takes `unsafe`.
#[cfg(unix)]
fn silent_link() -> Result<(Stdio, std::os::fd::OwnedFd)> {
    let (nic, end) = std::os::unix::net::UnixDatagram::pair()
        .map_err(|e| format!("cannot make the build link's socket: {e}"))?;
    Ok((std::os::fd::OwnedFd::from(nic).into(), end.into()))
}

/// No such system runs the check ([`refusal`]).
#[cfg(not(unix))]
fn silent_link() -> Result<(Stdio, ())> {
    Err("this system has no datagram socket pair for the build link".into())
}

/// The address of the console's whole line that says eth1 has a lease.
fn lease(console: &str) -> Option<Ipv4Addr> {
    let (_, rest) = console.split_once("init: nat-if=eth1 ")?;
    let (address, _) = rest.split_once(" (dhcp)")?;
    address.parse().ok()
}

/// The status line of the claim port's answer: any will do, since it is the
/// relay's own. Until it comes, each failure is tried again, within [`LIMIT`].
fn answer(vm: &Vm, address: Ipv4Addr) -> Result<String> {
    let to = SocketAddr::from((address, CLAIM_PORT));
    let request = format!("GET / HTTP/1.1\r\nHost: {to}\r\nConnection: close\r\n\r\n");
    let until = Instant::now() + LIMIT;
    loop {
        let last = ask(to, &request, Duration::from_secs(10));
        if let Ok(line) = &last
            && line.starts_with("HTTP/")
        {
            return Ok(line.clone());
        }
        if vm.exited() {
            return vm.fails(&format!(
                "the VM stopped before its claim port, {to}, answered; last, {}",
                said(&last)
            ));
        }
        if Instant::now() >= until {
            return vm.fails(&unanswered(address, &last));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// What the last request came to.
fn said(last: &std::io::Result<String>) -> String {
    match last {
        Ok(line) => format!("no HTTP status line, but `{line}`"),
        Err(e) => e.to_string(),
    }
}

/// Why the claim port of a VM that has its lease did not answer. macOS's
/// Local Network privacy is named where it is the likely cause: a process it
/// refuses gets `no route to host`, which would otherwise point at the VM.
fn unanswered(address: Ipv4Addr, last: &std::io::Result<String>) -> String {
    match last {
        Err(e) if e.kind() == ErrorKind::HostUnreachable => format!(
            "the VM has the lease {address}, and this program cannot reach it: no route to host. The likely cause is macOS's Local Network privacy. Allow the program that started this check in System Settings > Privacy & Security > Local Network, or run it from Terminal, which macOS exempts"
        ),
        _ => format!(
            "the VM has the lease {address}, and its claim port, {address}:{CLAIM_PORT}, gave no HTTP answer within {} s; last, {}",
            LIMIT.as_secs(),
            said(last)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Error;

    #[test]
    fn the_runner_boots_the_image_by_dhcp_on_the_nat() {
        assert_eq!(
            arguments(Path::new("image")),
            [
                OsString::from("--kernel"),
                Path::new("image").join("vmlinuz").into(),
                "--initrd".into(),
                Path::new("image").join("initramfs").into(),
                "--append".into(),
                "console=hvc0 quiet panic=-1 warden.net=dhcp warden.claim_token=appliance-check"
                    .into(),
                "--memory-mib".into(),
                "512".into(),
                "--nic".into(),
                "fd:0:52:54:00:62:77:01".into(),
                "--nic".into(),
                "nat:52:54:00:62:77:02".into(),
            ]
        );
    }

    #[test]
    fn it_is_refused_off_a_mac_with_apple_silicon_and_without_its_runner() {
        for (os, arch) in [
            ("linux", "aarch64"),
            ("macos", "x86_64"),
            ("windows", "x86_64"),
        ] {
            let why = refusal(os, arch, true).unwrap();
            assert!(
                why.ends_with("run it on a Mac with Apple silicon"),
                "{os} {arch}: {why}"
            );
        }
        assert_eq!(
            refusal("macos", "aarch64", false).unwrap(),
            "target/conformance/bin/vzrun is not built: run cargo xtask conformance build first"
        );
        assert_eq!(refusal("macos", "aarch64", true), None);
    }

    // The console is read as it arrives, so an address cut short must not be
    // taken for the lease.
    #[test]
    fn the_lease_is_read_from_a_whole_line() {
        let console = "init: build-if=eth0 up\r\ninit: nat-if=eth1 192.168.64.55 (dhcp)\r\n";
        assert_eq!(lease(console), Some(Ipv4Addr::new(192, 168, 64, 55)));
        for cut in [
            "",
            "init: build-if=eth0 up\r\n",
            "init: nat-if=eth1 192.168.64.5",
            "init: nat-if=eth1 100.64.0.1 (static)\r\n",
        ] {
            assert_eq!(lease(cut), None, "{cut:?}");
        }
    }

    #[test]
    fn no_route_to_host_alone_names_local_network_privacy() {
        let address = Ipv4Addr::new(192, 168, 64, 55);
        let privacy = "Local Network privacy";
        let why = unanswered(address, &Err(Error::from(ErrorKind::HostUnreachable)));
        assert!(
            why.starts_with("the VM has the lease 192.168.64.55, and this program cannot reach it: no route to host. ")
                && why.contains(privacy),
            "{why}"
        );
        for last in [
            Err(Error::from(ErrorKind::NetworkUnreachable)),
            Err(Error::from(ErrorKind::ConnectionRefused)),
            Err(Error::from(ErrorKind::TimedOut)),
            Ok(String::new()),
        ] {
            let why = unanswered(address, &last);
            assert!(
                why.contains("192.168.64.55:8301, gave no HTTP answer within 40 s")
                    && !why.contains(privacy),
                "{why}"
            );
        }
    }
}
