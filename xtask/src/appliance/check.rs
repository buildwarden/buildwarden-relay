//! `cargo xtask appliance check`: holds the host architecture's appliance,
//! built here or taken from CI, to its manifest, then boots it in qemu,
//! unprivileged, and requires what the conformance suites, whose upstream
//! link is static and whose relay serves on, do not see:
//!
//! - by DHCP, a lease on eth1, and an answer on the claim port through it;
//! - a relay that exits 1 powers the VM off;
//! - with no DHCP server, and with no claim token, the boot stops and
//!   powers the VM off;
//! - on `x86_64`, with no ACPI and so no power-off, a boot that stops resets
//!   the VM instead, which ends qemu (-no-reboot) as it ends Firecracker;
//! - with no DHCP server, and an upstream link whose carrier comes seconds
//!   after the link is up, all ten DISCOVERs are sent: the init waits for it;
//! - until then, for the twenty seconds of those DISCOVERs, it sends no
//!   IPv6 on either link: the firewall has no rule for any;
//! - with a static address, on a link where nothing else sends, it asks for
//!   its gateway by ARP from that address, so the host learns it without
//!   waiting for a connection to the claim port.
//!
//! The upstream link is qemu's user network, whose DHCP server and port
//! forward need no privilege. It runs on Linux and macOS.

use std::io::{Read, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::{dir, host_arch, sha256, verify};
use crate::Result;

const TOKEN: &str = "appliance-check";

/// How long each thing awaited may take: a boot is under a second under KVM
/// and about ten under emulation on a slow runner, and the init's DHCP gives
/// up after twenty.
const PATIENCE: Duration = Duration::from_secs(180);

/// A claim the relay takes and then fails: nothing answers at its resolver,
/// so it cannot reach the collector, replies 500 and exits 1.
const FAILING_CLAIM: &str = r#"{"collector_url":"https://collector.invalid","upstream_ca_certs":null,"upstream_dns":["192.0.2.53"],"build_link":{"prefix":"10.100.0.0/30","relay":"10.100.0.1","guest":"10.100.0.2"}}"#;

pub fn run(root: &Path) -> Result {
    let arch = host_arch()?;
    let dir = dir(root, arch);
    let sum = verify(&dir, arch, sha256)?;
    println!(
        "appliance check: ok: the files are the ones manifest.json describes; its sha256 is {sum}"
    );
    let accel = accelerator();
    println!("appliance check: {arch}, by {}", accel.1);
    let machine = Machine {
        arch,
        dir: &dir,
        accel: accel.0,
        captures: &super::dir(root, "work"),
    };

    let port = free_port()?;
    let vm = machine.boot(&token_word(), &Upstream::Dhcp(port))?;
    vm.says("init: nat-if=eth1 10.0.2.15 (dhcp)")?;
    vm.says("init: firewall set")?;
    let reply = vm.asks(port, "GET / HTTP/1.1\r\n")?;
    println!("appliance check: ok: a DHCP lease, and `{reply}` on the claim port");
    let claim = format!(
        "POST /v1/claim HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        FAILING_CLAIM.len()
    );
    let reply = vm.asks(port, &claim)?;
    if !reply.contains(" 500 ") {
        return vm.fails(&format!(
            "a claim whose collector cannot be reached got `{reply}`, not a 500"
        ));
    }
    vm.ends("init: relay exited (1)", End::PowerOff)?;
    println!("appliance check: ok: the relay exits 1 and the VM powers off");

    let mut vm = machine.boot(&token_word(), &Upstream::Late)?;
    // The kernel drops what is sent on a link with no carrier and tells the
    // sender nothing. On a boot the carrier can be milliseconds late, which
    // nothing outside the VM can force, so here it is seconds late: an init
    // that does not wait for it loses its first DISCOVERs each time.
    vm.says("init: build-if=eth0 up")?;
    std::thread::sleep(Duration::from_secs(3));
    vm.monitor("set_link upstream-nic on")?;
    vm.ends(
        "init: stopped: no DHCP lease on eth1 (warden.net=dhcp)",
        End::PowerOff,
    )?;
    println!("appliance check: ok: with no DHCP server the boot stops and the VM powers off");
    machine.sent_discovers_and_no_ipv6()?;
    println!(
        "appliance check: ok: it sent all 10 DISCOVERs, once its late upstream link had a carrier"
    );
    println!("appliance check: ok: it sent no IPv6 on either link");

    // Unasked, the appliance sends nothing from a static address, so the
    // host learns it only by asking for it, which a hypervisor's switch
    // (Hyper-V's) can take a minute to do.
    let (address, gateway) = (Ipv4Addr::new(192, 0, 2, 5), Ipv4Addr::new(192, 0, 2, 1));
    let words = format!(
        "{} warden.net=static warden.nat_ip={address} warden.nat_prefix=24 warden.nat_gw={gateway}",
        token_word()
    );
    let vm = machine.boot(&words, &Upstream::Silent)?;
    vm.says(&format!(
        "init: nat-if=eth1 announced to its gateway {gateway}"
    ))?;
    machine.asked_for(&vm, address, gateway)?;
    drop(vm);
    println!(
        "appliance check: ok: with a static address it asks for its gateway by ARP from that address"
    );

    machine.boot("", &Upstream::Silent)?.ends(
        "init: stopped: warden.claim_token is missing",
        End::PowerOff,
    )?;
    println!("appliance check: ok: with no claim token the boot stops and the VM powers off");

    // A machine with no power-off, as Firecracker's: the kernel halts on a
    // power-off and the VM stays up, so the init resets it. On x86_64 that
    // is no ACPI, and the reset is the keyboard controller's, which
    // reboot=k names as a launcher of such a machine does. aarch64's virt
    // machine powers off by PSCI, which cannot be taken away.
    if arch == "x86_64" {
        machine
            .boot("acpi=off reboot=k", &Upstream::Silent)?
            .ends("init: stopped: warden.claim_token is missing", End::Restart)?;
        println!(
            "appliance check: ok: with no ACPI, and so no power-off, the boot stops and the VM resets"
        );
    }
    Ok(())
}

/// The boot key that gives the relay the checks' claim token.
pub(super) fn token_word() -> String {
    format!("warden.claim_token={TOKEN}")
}

/// qemu's accelerator and how the check names it: the host's own where it
/// opens, emulation otherwise.
pub(super) fn accelerator() -> (&'static str, &'static str) {
    if cfg!(target_os = "macos") {
        return ("hvf", "HVF");
    }
    let kvm = std::fs::File::options()
        .read(true)
        .write(true)
        .open("/dev/kvm");
    match kvm {
        Ok(_) => ("kvm", "KVM"),
        Err(_) => ("tcg", "emulation: /dev/kvm does not open"),
    }
}

/// A loopback port nothing has, as far as can be told: qemu takes it a
/// moment later.
fn free_port() -> Result<u16> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .map_err(|e| format!("cannot take a loopback port: {e}"))
}

/// How a VM is to end: the init powers it off where the kernel can, and
/// resets it otherwise.
#[derive(Clone, Copy)]
pub(super) enum End {
    PowerOff,
    Restart,
}

/// The links, in the order of the NICs.
const LINKS: [&str; 2] = ["build", "upstream"];

/// What eth1 is linked to.
enum Upstream {
    /// qemu's user network: a DHCP server, and this loopback port forwarded
    /// to the claim port.
    Dhcp(u16),
    /// A link with nothing on it.
    Silent,
    /// The same, with no carrier until `set_link upstream-nic on`.
    Late,
}

/// An appliance and how qemu runs it.
struct Machine<'a> {
    arch: &'a str,
    dir: &'a Path,
    accel: &'a str,
    /// Where each boot leaves what its links carried, `<link>.pcap`.
    captures: &'a Path,
}

impl Machine<'_> {
    /// Boots the appliance as the conformance targets do, `words` added to
    /// its command line.
    fn boot(&self, words: &str, upstream: &Upstream) -> Result<Vm> {
        let (machine, console) = match self.arch {
            "x86_64" => ("q35", "ttyS0"),
            _ => ("virt", "ttyAMA0"),
        };
        let cpu = if self.accel == "tcg" { "max" } else { "host" };
        let late = matches!(upstream, Upstream::Late);
        let upstream = match upstream {
            Upstream::Dhcp(port) => {
                format!("user,id=upstream,hostfwd=tcp:127.0.0.1:{port}-:8301")
            }
            Upstream::Silent | Upstream::Late => "hubport,id=upstream,hubid=1".into(),
        };
        let program = format!("qemu-system-{}", self.arch);
        let mut command = Command::new(&program);
        command
            .args(["-machine", machine, "-accel", self.accel, "-cpu", cpu])
            .args(["-m", "512"])
            .arg("-kernel")
            .arg(self.dir.join("vmlinuz"))
            .arg("-initrd")
            .arg(self.dir.join("initramfs"))
            .arg("-append")
            .arg(format!("console={console} quiet panic=-1 {words}"))
            .args(["-nodefaults", "-no-user-config", "-display", "none"])
            .arg("-no-reboot")
            .args(["-device", "virtio-rng-pci,disable-legacy=on"]);
        // The build link's NIC is the first, and has nothing on it.
        // A second port on each hub, with nothing on it either: a hub of one
        // takes the first frame and no more, and the NIC then stalls.
        for (id, hub) in [("build-sink", 0), ("upstream-sink", 1)] {
            command
                .arg("-netdev")
                .arg(format!("hubport,id={id},hubid={hub}"));
        }
        std::fs::create_dir_all(self.captures)
            .map_err(|e| format!("cannot make {}: {e}", self.captures.display()))?;
        for (id, netdev) in LINKS
            .into_iter()
            .zip(["hubport,id=build,hubid=0", &upstream])
        {
            command
                .args(["-netdev", netdev, "-device"])
                .arg(format!(
                    "virtio-net-pci,id={id}-nic,netdev={id},romfile=,disable-legacy=on"
                ))
                .arg("-object")
                .arg(format!(
                    "filter-dump,id={id}-dump,netdev={id},file={}",
                    self.capture(id).display()
                ));
        }
        if late {
            // The console and qemu's monitor share the standard streams. The
            // VM is held (-S) until the monitor has taken the carrier away.
            command.args(["-serial", "mon:stdio", "-S"]);
            command.stdin(Stdio::piped());
        } else {
            command.args(["-serial", "stdio"]).stdin(Stdio::null());
        }
        let mut vm = Vm::start(&mut command)?;
        if late {
            // Control-A c: from the console to the monitor.
            vm.monitor("\u{1}cset_link upstream-nic off")?;
            vm.monitor("cont")?;
        }
        Ok(vm)
    }

    fn capture(&self, link: &str) -> PathBuf {
        self.captures.join(format!("{link}.pcap"))
    }

    /// Holds what the last boot's links carried. With nothing else on
    /// either, every frame is the appliance's, and its ten DISCOVERs are
    /// among them: none was lost, and an empty capture is not taken for
    /// silence.
    fn sent_discovers_and_no_ipv6(&self) -> Result {
        for link in LINKS {
            let path = self.capture(link);
            let pcap =
                std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            let (all, ipv6) = frames(&pcap)
                .ok_or_else(|| format!("{} is not a whole capture", path.display()))?;
            if ipv6 > 0 {
                return Err(format!(
                    "the appliance sent {ipv6} IPv6 frames on its {link} link, and its firewall has no rule for any: {}",
                    path.display()
                ));
            }
            if link == "upstream" && all < 10 {
                return Err(format!(
                    "{} has {all} frames, fewer than the init's 10 DISCOVERs: the appliance did not send the others. The kernel drops a frame, and reports nothing, on a link that is not ready to send, so the init must wait until it is",
                    path.display()
                ));
            }
        }
        Ok(())
    }

    /// Waits until the running `vm`'s upstream link has carried an ARP
    /// request from `address` for `gateway`. Nothing else is on the link, so
    /// the request is the appliance's, and unanswered it is sent again.
    fn asked_for(&self, vm: &Vm, address: Ipv4Addr, gateway: Ipv4Addr) -> Result {
        let path = self.capture("upstream");
        let until = Instant::now() + PATIENCE;
        loop {
            // qemu writes the capture as the frames pass: one read may end
            // within a frame, and a later one has it whole.
            let pcap = std::fs::read(&path).unwrap_or_default();
            if records(&pcap).is_some_and(|frames| asks_for(&frames, address, gateway)) {
                return Ok(());
            }
            if vm.exited() || Instant::now() >= until {
                return vm.fails(&format!(
                    "the appliance sent no ARP request from its static address {address} for its gateway {gateway}, so the host learns the address only when it asks for it: {}",
                    path.display()
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// How many of a capture's frames there are, and how many of them are IPv6;
/// `None` when it is no whole capture.
fn frames(pcap: &[u8]) -> Option<(usize, usize)> {
    const IPV6: [u8; 2] = [0x86, 0xdd];
    let all = records(pcap)?;
    let ipv6 = all
        .iter()
        .filter(|frame| frame.get(12..14) == Some(&IPV6))
        .count();
    Some((all.len(), ipv6))
}

/// A capture's frames; `None` when it is no whole capture. It is qemu's, so
/// in the byte order of this host.
fn records(pcap: &[u8]) -> Option<Vec<&[u8]>> {
    let (header, mut rest) = pcap.split_at_checked(24)?;
    if header[..4] != 0xa1b2_c3d4_u32.to_ne_bytes() {
        return None;
    }
    let mut frames = Vec::new();
    while !rest.is_empty() {
        // A record: seconds, microseconds, the length kept, the length sent.
        let (record, more) = rest.split_at_checked(16)?;
        let len = u32::from_ne_bytes(record[8..12].try_into().ok()?);
        let (frame, more) = more.split_at_checked(usize::try_from(len).ok()?)?;
        frames.push(frame);
        rest = more;
    }
    Some(frames)
}

/// Whether one of `frames` is an ARP request from `address` for `gateway`.
fn asks_for(frames: &[&[u8]], address: Ipv4Addr, gateway: Ipv4Addr) -> bool {
    // Ethernet's type, then ARP's: Ethernet and IPv4, their lengths, a
    // request; the sender's MAC and IPv4 address, the target's.
    const REQUEST: [u8; 10] = [0x08, 0x06, 0, 1, 0x08, 0, 6, 4, 0, 1];
    frames.iter().any(|frame| {
        frame.get(12..22) == Some(&REQUEST)
            && frame.get(28..32) == Some(&address.octets())
            && frame.get(38..42) == Some(&gateway.octets())
    })
}

/// Adds what `stream` gives to `console`, until it ends.
fn collect(mut stream: Box<dyn Read + Send>, console: &Mutex<String>) {
    let mut buf = [0; 4096];
    while let Ok(n @ 1..) = stream.read(&mut buf) {
        console
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_str(&String::from_utf8_lossy(&buf[..n]));
    }
}

/// A running VM, killed when it is dropped.
pub(super) struct Vm {
    child: Mutex<Child>,
    console: Arc<Mutex<String>>,
}

impl Drop for Vm {
    fn drop(&mut self) {
        let child = self.child.get_mut().unwrap_or_else(PoisonError::into_inner);
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Vm {
    /// Starts `command`, which runs one VM and ends with it, and collects
    /// what the VM's console and the program itself say.
    pub(super) fn start(command: &mut Command) -> Result<Self> {
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run {}: {e}", command.get_program().display()))?;
        let console = Arc::new(Mutex::new(String::new()));
        for stream in [
            child
                .stdout
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
            child
                .stderr
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
        ]
        .into_iter()
        .flatten()
        {
            let console = Arc::clone(&console);
            std::thread::spawn(move || collect(stream, &console));
        }
        Ok(Self {
            child: Mutex::new(child),
            console,
        })
    }

    fn console(&self) -> String {
        self.console
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Gives a [`Upstream::Late`] VM's monitor a command.
    fn monitor(&mut self, command: &str) -> Result {
        let child = self.child.get_mut().unwrap_or_else(PoisonError::into_inner);
        let mut to = child.stdin.as_ref().ok_or("this VM has no monitor")?;
        writeln!(to, "{command}").map_err(|e| format!("qemu's monitor: {e}"))
    }

    pub(super) fn exited(&self) -> bool {
        let mut child = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        matches!(child.try_wait(), Ok(Some(_)))
    }

    pub(super) fn fails<T>(&self, why: &str) -> Result<T> {
        Err(format!("{why}; the console:\n{}", self.console()))
    }

    /// Waits until the console has `line`.
    fn says(&self, line: &str) -> Result {
        self.awaits(line, |console| console.contains(line).then_some(()))
    }

    /// Waits until `find` finds something in the console, and returns it;
    /// `line` is what the VM did not say when it finds nothing.
    pub(super) fn awaits<T>(&self, line: &str, find: impl Fn(&str) -> Option<T>) -> Result<T> {
        let until = Instant::now() + PATIENCE;
        loop {
            if let Some(found) = find(&self.console()) {
                return Ok(found);
            }
            if self.exited() || Instant::now() >= until {
                // What it said last may still be on its way.
                std::thread::sleep(Duration::from_millis(200));
                return match find(&self.console()) {
                    Some(found) => Ok(found),
                    None => self.fails(&format!("the appliance did not say `{line}`")),
                };
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits until the console has `line` and the VM has ended as `end`
    /// says, by the kernel's own last line: qemu ends on a reset too
    /// (-no-reboot), so its exit alone does not tell the two apart. A kernel
    /// that panics ends qemu too, so the console must have none.
    pub(super) fn ends(&self, line: &str, end: End) -> Result {
        self.says(line)?;
        let until = Instant::now() + PATIENCE;
        while !self.exited() {
            if Instant::now() >= until {
                return self.fails(&format!("the VM is still on after `{line}`"));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let console = self.console();
        if console.contains("Kernel panic") {
            return self.fails("the kernel panicked where the init was to end the VM");
        }
        let (said, how) = match end {
            End::PowerOff => ("reboot: Power down", "powered off"),
            End::Restart => ("reboot: Restarting system", "reset"),
        };
        if !console.contains(said) {
            return self.fails(&format!(
                "the VM ended after `{line}`, but was not {how}: the kernel did not say `{said}`"
            ));
        }
        Ok(())
    }

    /// The status line of the reply to a request on the forwarded port: its
    /// start line and headers, then the failing claim when it is a POST.
    /// qemu takes the connection before the relay listens and then closes
    /// it, so a connection with no reply is tried again.
    fn asks(&self, port: u16, head: &str) -> Result<String> {
        let body = if head.starts_with("POST") {
            FAILING_CLAIM
        } else {
            ""
        };
        let request = format!("{head}Host: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n{body}");
        let to = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let until = Instant::now() + PATIENCE;
        loop {
            let line = ask(to, &request, PATIENCE).unwrap_or_default();
            if line.starts_with("HTTP/1.1 ") {
                return Ok(line);
            }
            if self.exited() || Instant::now() >= until {
                return self.fails(&format!("no HTTP answer on the claim port, but `{line}`"));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// The first line of the answer to `request` at `to`, each part of which may
/// take `patience`.
pub(super) fn ask(to: SocketAddr, request: &str, patience: Duration) -> std::io::Result<String> {
    let mut stream = TcpStream::connect_timeout(&to, Duration::from_secs(5))?;
    stream.set_read_timeout(Some(patience))?;
    stream.write_all(request.as_bytes())?;
    let mut reply = Vec::new();
    let mut buf = [0; 1024];
    while !reply.contains(&b'\n') {
        match stream.read(&mut buf)? {
            0 => break,
            n => reply.extend_from_slice(&buf[..n]),
        }
    }
    let reply = String::from_utf8_lossy(&reply);
    Ok(reply.lines().next().unwrap_or_default().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_captures_ipv6_frames_are_counted() {
        let mut pcap = 0xa1b2_c3d4_u32.to_ne_bytes().to_vec();
        pcap.resize(24, 0);
        assert_eq!(frames(&pcap), Some((0, 0)));
        for kind in [[8, 0], [0x86, 0xdd], [8, 6]] {
            let mut record = [0; 16];
            record[8..12].copy_from_slice(&60_u32.to_ne_bytes());
            let mut frame = [0; 60];
            frame[12..14].copy_from_slice(&kind);
            pcap.extend_from_slice(&record);
            pcap.extend_from_slice(&frame);
        }
        assert_eq!(frames(&pcap), Some((3, 1)));
        assert_eq!(frames(&pcap[..pcap.len() - 1]), None);
        assert_eq!(frames(b"no capture, but long enough"), None);
    }

    #[test]
    fn an_arp_request_is_found_by_its_addresses() {
        let (address, gateway) = (Ipv4Addr::new(192, 0, 2, 5), Ipv4Addr::new(192, 0, 2, 1));
        let mut request = [0_u8; 60];
        request[..6].fill(0xff);
        request[12..22].copy_from_slice(&[0x08, 0x06, 0, 1, 0x08, 0, 6, 4, 0, 1]);
        request[28..32].copy_from_slice(&address.octets());
        request[38..42].copy_from_slice(&gateway.octets());
        assert!(asks_for(&[&request], address, gateway));
        // For another address, from another, a reply, or not ARP.
        assert!(!asks_for(&[&request], address, address));
        assert!(!asks_for(&[&request], gateway, gateway));
        for (at, byte) in [(21, 2), (13, 0)] {
            let mut other = request;
            other[at] = byte;
            assert!(!asks_for(&[&other], address, gateway));
        }
        assert!(!asks_for(&[], address, gateway));
    }
}
