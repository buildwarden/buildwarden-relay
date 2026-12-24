//! `cargo xtask appliance check-firewall`: holds the init's firewall to
//! appliance/firewall.nft, as root on Linux, in network namespaces of its
//! own.
//!
//! The init has no nft: it encodes its rules itself. Its own code sets them
//! in one namespace and `nft -f appliance/firewall.nft` sets the file's in
//! another, and what the kernel then has in each must be the same, expression
//! for expression. Then, with the init's in force between a build and an
//! upstream, probes hold that they do what the file's comments say: each
//! probe the rules are to stop gets through before they are set, so that one
//! that fails, fails for the rules.

#[cfg(not(target_os = "linux"))]
pub fn check(_: &std::path::Path) -> crate::Result {
    Err(format!(
        "the appliance's firewall is Linux's, and this host is {}: run check-firewall on Linux, as root",
        std::env::consts::OS
    ))
}

#[cfg(target_os = "linux")]
pub use linux::check;

#[cfg(target_os = "linux")]
mod linux {
    use std::io::{Read as _, Write as _};
    use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
    use std::os::fd::OwnedFd;
    use std::path::Path;
    use std::time::Duration;

    use nix::sched::{CloneFlags, setns};
    use nix::sys::socket::{AddressFamily, SockFlag, SockProtocol, SockType, socket};

    use crate::Result;
    use crate::cmd::Cmd;

    const RULES: &str = "appliance/firewall.nft";

    /// The relay's address on the build link, and on the upstream link.
    const RELAY: Ipv4Addr = Ipv4Addr::new(10, 100, 0, 1);
    const RELAY_UP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
    const BUILD: Ipv4Addr = Ipv4Addr::new(10, 100, 0, 2);
    const UPSTREAM: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
    /// An address of the upstream's beyond its link: any address to the
    /// build.
    const ANY: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 7);

    /// The ports the relay serves the build, by redirection, and its own.
    const REDIRECTED: [u16; 3] = [80, 443, 53];
    const CONTROL: u16 = 8300;
    const CLAIM: u16 = 8301;
    /// A port the relay redirects nothing of, where the upstream listens.
    const OTHER: u16 = 8080;

    pub fn check(root: &Path) -> Result {
        if !nix::unistd::geteuid().is_root() {
            return Err("check-firewall sets firewalls in network namespaces of its own: run it as root (`sudo env \"PATH=$PATH\" target/debug/xtask appliance check-firewall`)".into());
        }
        same(root)?;
        println!(
            "appliance check-firewall: ok: the init's rules are {RULES}, as the kernel has them"
        );
        probes()?;
        println!(
            "appliance check-firewall: ok: they let through what the relay serves and stop the rest"
        );
        Ok(())
    }

    /// A network namespace, removed when it is dropped.
    struct Namespace(String);

    impl Drop for Namespace {
        fn drop(&mut self) {
            let _ = ip(&["netns", "del", &self.0]);
        }
    }

    fn ip(args: &[&str]) -> Result<String> {
        Cmd::new("ip", Path::new("/")).args(args).read()
    }

    impl Namespace {
        fn new(what: &str) -> Result<Self> {
            let name = format!("bw-firewall-{}-{what}", std::process::id());
            ip(&["netns", "add", &name])?;
            let namespace = Namespace(name);
            namespace.ip(&["link", "set", "lo", "up"])?;
            Ok(namespace)
        }

        fn ip(&self, args: &[&str]) -> Result<String> {
            ip(&[&["-n", &self.0], args].concat())
        }

        /// Runs `f` on a thread in the namespace: a socket it opens stays
        /// of the namespace wherever it is then used.
        fn run<T: Send>(&self, f: impl FnOnce() -> Result<T> + Send) -> Result<T> {
            let path = format!("/run/netns/{}", self.0);
            std::thread::scope(|s| {
                s.spawn(|| {
                    let namespace = std::fs::File::open(&path)
                        .map_err(|e| format!("cannot open {path}: {e}"))?;
                    setns(namespace, CloneFlags::CLONE_NEWNET)
                        .map_err(|e| format!("cannot enter {path}: {e}"))?;
                    f()
                })
                .join()
                .map_err(|_| "a probe panicked".to_string())?
            })
        }

        /// The rule set the kernel has: its tables and chains in nft's
        /// words, and each rule's expressions as nft's netlink trace prints
        /// them, but for the handles, which only count.
        fn rules(&self, root: &Path) -> Result<String> {
            let out = Cmd::new("ip", root)
                .args(["netns", "exec", &self.0])
                .args(["nft", "--debug=netlink", "list", "ruleset"])
                .read()?;
            Ok(without_handles(&out))
        }
    }

    /// The trace heads each rule with `<family> <table> <chain> <handle>`,
    /// and with the handle of the one before it from the second on.
    fn without_handles(trace: &str) -> String {
        let mut out = String::new();
        for line in trace.lines() {
            let line = line.trim_end();
            out.push_str(if line.starts_with("ip ") {
                line.trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ')
            } else {
                line
            });
            out.push('\n');
        }
        out
    }

    fn same(root: &Path) -> Result {
        let (ours, file) = (Namespace::new("init")?, Namespace::new("nft")?);
        ours.run(|| relay_init::firewall::set("eth0", "eth1"))?;
        Cmd::new("ip", root)
            .args(["netns", "exec", &file.0, "nft", "-f", RULES])
            .run()?;
        let (ours, file) = (ours.rules(root)?, file.rules(root)?);
        // A trace with no expression would make any two rule sets agree.
        if !file.contains("[ redir") || !file.contains("[ masq") {
            return Err(format!(
                "nft's trace of {RULES} has no expressions to compare:\n{file}"
            ));
        }
        if ours == file {
            return Ok(());
        }
        let differs = ours
            .lines()
            .zip(file.lines())
            .enumerate()
            .find(|(_, (a, b))| a != b)
            .map_or_else(
                || "one goes on where the other ends".to_string(),
                |(i, (a, b))| format!("line {}: the init's `{a}`, the file's `{b}`", i + 1),
            );
        Err(format!(
            "the init's firewall is not {RULES}: {differs}\nthe init's:\n{ours}\nthe file's:\n{file}"
        ))
    }

    /// One thing sent, from one side to an address, and whether the rules
    /// let it be answered.
    struct Probe<'a> {
        from: &'a Namespace,
        side: &'static str,
        what: What,
        to: Ipv4Addr,
        /// What answers: the relay, or the upstream.
        by: Option<&'static str>,
    }

    #[derive(Clone, Copy, Debug)]
    enum What {
        Tcp(u16),
        Udp(u16),
        Ping,
    }

    fn probes() -> Result {
        let (build, relay, upstream) = (
            Namespace::new("build")?,
            Namespace::new("relay")?,
            Namespace::new("upstream")?,
        );
        link(&relay, "eth0", RELAY, &build, BUILD)?;
        link(&relay, "eth1", RELAY_UP, &upstream, UPSTREAM)?;
        build.ip(&["route", "add", "default", "via", &RELAY.to_string()])?;
        relay.ip(&["route", "add", "default", "via", &UPSTREAM.to_string()])?;
        // The upstream knows the way back to the build, so that what is
        // forwarded would be answered.
        upstream.ip(&["route", "add", "default", "via", &RELAY_UP.to_string()])?;
        upstream.ip(&["addr", "add", &format!("{ANY}/32"), "dev", "lo"])?;
        relay.run(|| {
            std::fs::write("/proc/sys/net/ipv4/ip_forward", "1")
                .map_err(|e| format!("cannot turn forwarding on: {e}"))
        })?;
        serve(
            &relay,
            "relay",
            Ipv4Addr::UNSPECIFIED,
            &[80, 443, 53, CONTROL, CLAIM, OTHER],
        )?;
        // At the address asked: a UDP answer from the link's is not one.
        serve(&upstream, "upstream", ANY, &[80, 443, 53, OTHER])?;

        let probe = |from, side, what, to, by| Probe {
            from,
            side,
            what,
            to,
            by,
        };
        let relays = Some("relay");
        let mut all = vec![
            probe(&build, "build", What::Udp(53), ANY, relays),
            probe(&build, "build", What::Udp(53), RELAY, relays),
            probe(&build, "build", What::Tcp(CONTROL), RELAY, relays),
            probe(&build, "build", What::Tcp(CLAIM), RELAY, None),
            probe(&build, "build", What::Tcp(CLAIM), RELAY_UP, None),
            probe(&build, "build", What::Ping, RELAY, None),
            // Forwarding.
            probe(&build, "build", What::Tcp(OTHER), ANY, None),
            probe(&build, "build", What::Udp(OTHER), ANY, None),
            probe(&build, "build", What::Ping, ANY, None),
            probe(&upstream, "upstream", What::Tcp(OTHER), BUILD, None),
            probe(&upstream, "upstream", What::Tcp(CLAIM), RELAY_UP, relays),
            probe(&upstream, "upstream", What::Udp(53), RELAY_UP, None),
            probe(&upstream, "upstream", What::Ping, RELAY_UP, None),
            // The relay's own.
            probe(&relay, "relay", What::Tcp(443), ANY, Some("upstream")),
            probe(&relay, "relay", What::Udp(53), ANY, Some("upstream")),
            probe(&relay, "relay", What::Ping, ANY, Some("upstream")),
        ];
        for port in REDIRECTED {
            all.push(probe(&build, "build", What::Tcp(port), ANY, relays));
        }
        for port in [80, 443, 53, CONTROL, OTHER] {
            all.push(probe(
                &upstream,
                "upstream",
                What::Tcp(port),
                RELAY_UP,
                None,
            ));
        }
        // The build itself serves, for the probe that is forwarded to it.
        serve(&build, "build", BUILD, &[OTHER])?;

        for p in all.iter().filter(|p| p.by.is_none()) {
            if p.send()?.is_none() {
                return Err(format!(
                    "{p} is not answered with no firewall either: the probe shows nothing"
                ));
            }
        }
        relay.run(|| relay_init::firewall::set("eth0", "eth1"))?;
        for p in &all {
            let got = p.send()?;
            if got.as_deref() != p.by {
                return Err(format!(
                    "{p} is answered by {}, and is to be answered by {}",
                    got.as_deref().unwrap_or("nothing"),
                    p.by.unwrap_or("nothing")
                ));
            }
            println!(
                "appliance check-firewall: ok: {p}: {}",
                p.by.map_or("dropped".into(), |by| format!("answered by the {by}"))
            );
        }
        Ok(())
    }

    /// Links `relay` by its interface `name` to `other`, each with its
    /// address.
    fn link(
        relay: &Namespace,
        name: &str,
        address: Ipv4Addr,
        other: &Namespace,
        others: Ipv4Addr,
    ) -> Result {
        relay.ip(&[
            "link", "add", name, "type", "veth", "peer", "name", "peer0", "netns", &other.0,
        ])?;
        for (namespace, name, address) in [(relay, name, address), (other, "peer0", others)] {
            namespace.ip(&["addr", "add", &format!("{address}/24"), "dev", name])?;
            namespace.ip(&["link", "set", name, "up"])?;
        }
        Ok(())
    }

    /// Answers `name` to whatever comes, by TCP and UDP, on each port at
    /// `at`, until the process ends.
    fn serve(namespace: &Namespace, name: &'static str, at: Ipv4Addr, ports: &[u16]) -> Result {
        for port in ports {
            let at = SocketAddr::from((at, *port));
            let (tcp, udp) = namespace.run(|| {
                let bound = |e| format!("cannot listen at {at} in {}: {e}", namespace.0);
                Ok((
                    TcpListener::bind(at).map_err(bound)?,
                    UdpSocket::bind(at).map_err(bound)?,
                ))
            })?;
            std::thread::spawn(move || {
                for mut stream in tcp.incoming().flatten() {
                    let _ = stream.write_all(name.as_bytes());
                }
            });
            std::thread::spawn(move || {
                let mut buf = [0; 64];
                while let Ok((_, from)) = udp.recv_from(&mut buf) {
                    let _ = udp.send_to(name.as_bytes(), from);
                }
            });
        }
        Ok(())
    }

    /// How long an answer may take: every one that comes is a local one.
    const WAIT: Duration = Duration::from_secs(1);

    impl std::fmt::Display for Probe<'_> {
        fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            let what = match self.what {
                What::Tcp(port) => format!("tcp to {}:{port}", self.to),
                What::Udp(port) => format!("udp to {}:{port}", self.to),
                What::Ping => format!("ping to {}", self.to),
            };
            write!(f, "the {}'s {what}", self.side)
        }
    }

    impl Probe<'_> {
        /// Who answered, if any did.
        fn send(&self) -> Result<Option<String>> {
            self.from.run(|| {
                let answer = match self.what {
                    What::Tcp(port) => tcp(self.to, port),
                    What::Udp(port) => udp(self.to, port),
                    What::Ping => ping(self.to),
                };
                Ok(answer.ok())
            })
        }
    }

    fn tcp(to: Ipv4Addr, port: u16) -> std::io::Result<String> {
        let mut stream = TcpStream::connect_timeout(&SocketAddr::from((to, port)), WAIT)?;
        stream.set_read_timeout(Some(WAIT))?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer)?;
        Ok(answer)
    }

    fn udp(to: Ipv4Addr, port: u16) -> std::io::Result<String> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        socket.set_read_timeout(Some(WAIT))?;
        socket.connect((to, port))?;
        socket.send(b"?")?;
        let mut buf = [0; 64];
        let n = socket.recv(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf[..n]).into_owned())
    }

    /// An ICMP echo request, answered by the owner of the address.
    fn ping(to: Ipv4Addr) -> std::io::Result<String> {
        let raw: OwnedFd = socket(
            AddressFamily::Inet,
            SockType::Raw,
            SockFlag::empty(),
            SockProtocol::Icmp,
        )?;
        // A raw socket's reads and writes are a UDP socket's.
        let socket = UdpSocket::from(raw);
        socket.set_read_timeout(Some(WAIT))?;
        // Echo request, code 0, and the checksum of the rest, all zero.
        socket.send_to(&[8, 0, 0xf7, 0xff, 0, 0, 0, 0], (to, 0))?;
        let mut buf = [0; 128];
        loop {
            let (n, from) = socket.recv_from(&mut buf)?;
            // An IPv4 header of 20 bytes, then an echo reply.
            if from.ip() == IpAddr::V4(to) && n >= 28 && buf[20] == 0 {
                let by = if to == ANY || to == UPSTREAM {
                    "upstream"
                } else {
                    "relay"
                };
                return Ok(by.into());
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_trace_is_compared_without_its_handles_alone() {
            let trace = "ip relay input 12 11 \n  [ cmp eq reg 1 0x00005000 ]\n\ttcp dport 80\n";
            assert_eq!(
                without_handles(trace),
                "ip relay input\n  [ cmp eq reg 1 0x00005000 ]\n\ttcp dport 80\n"
            );
        }
    }
}
