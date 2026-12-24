use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use super::{Connector, Egress, Refused, Resolving};

use crate::clock::{Clock, SystemClock};
use crate::dns::resolver::Resolver;
use crate::io::{BoxFuture, BoxStream, DatagramDialer, Datagrams, Dialer};
use crate::log::{Lines, Log};
use crate::proxy::Upstream;
use crate::tls::{self, Authority, Interceptor};

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
}

/// A resolver that answers every A query with 203.0.113.1 and 10.0.0.7.
struct Dns {
    at: SocketAddr,
    answer: Mutex<Option<Vec<u8>>>,
}

impl Datagrams for Dns {
    fn recv(&self) -> BoxFuture<'_, std::io::Result<(Vec<u8>, SocketAddr)>> {
        let (at, answer) = (self.at, self.answer.lock().unwrap().take());
        Box::pin(async move {
            match answer {
                Some(a) => Ok((a, at)),
                None => std::future::pending().await,
            }
        })
    }

    fn send<'a>(&'a self, q: &'a [u8], _: SocketAddr) -> BoxFuture<'a, std::io::Result<()>> {
        let a_query = q[q.len() - 4..q.len() - 2] == [0, 1];
        let mut out = q[..2].to_vec();
        out.extend_from_slice(&[0x81, 0x80, 0, 1, 0, if a_query { 2 } else { 0 }, 0, 0, 0, 0]);
        out.extend_from_slice(&q[12..]);
        if a_query {
            for addr in [[203, 0, 113, 1], [10, 0, 0, 7]] {
                out.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
                out.extend_from_slice(&addr);
            }
        }
        *self.answer.lock().unwrap() = Some(out);
        Box::pin(async { Ok(()) })
    }
}

struct Udp;

impl DatagramDialer for Udp {
    fn open(&self, at: SocketAddr) -> BoxFuture<'_, std::io::Result<Box<dyn Datagrams>>> {
        Box::pin(async move {
            let answer = Mutex::new(None);
            Ok(Box::new(Dns { at, answer }) as Box<dyn Datagrams>)
        })
    }
}

/// A dialer whose every stream's far end, and where it went, go to the
/// test.
struct Memory(mpsc::UnboundedSender<(String, u16, DuplexStream)>);

impl Dialer for Memory {
    fn dial<'a>(&'a self, host: &'a str, port: u16) -> BoxFuture<'a, std::io::Result<BoxStream>> {
        let (near, far) = tokio::io::duplex(1 << 16);
        let _ = self.0.send((host.to_owned(), port, far));
        Box::pin(async move { Ok(Box::new(near) as BoxStream) })
    }
}

type Dialed = mpsc::UnboundedReceiver<(String, u16, DuplexStream)>;

fn connector(
    egress: Egress,
    tls: Option<Arc<rustls::ClientConfig>>,
) -> (Connector, Dialed, Arc<Lines>) {
    connector_through(Ipv4Addr::new(192, 0, 2, 1), egress, tls)
}

fn connector_through(
    resolver: Ipv4Addr,
    egress: Egress,
    tls: Option<Arc<rustls::ClientConfig>>,
) -> (Connector, Dialed, Arc<Lines>) {
    let (tx, streams) = mpsc::unbounded_channel();
    let memory: Arc<dyn Dialer> = Arc::new(Memory(tx));
    let resolver = Resolver::new(
        vec![resolver],
        Arc::new(Udp),
        Arc::clone(&memory),
        1,
        Arc::new(Lines::default()),
    );
    let log = Arc::new(Lines::default());
    let logged = Arc::clone(&log) as Arc<dyn Log>;
    (
        Connector::new(resolver, memory, egress, tls, logged),
        streams,
        log,
    )
}

fn link() -> Egress {
    Egress {
        link: Some((Ipv4Addr::new(10, 0, 0, 0), 24)),
        allow: Vec::new(),
    }
}

fn refused(egress: &Egress, addr: &str) -> Option<Refused> {
    egress.refuses(addr.parse().unwrap())
}

/// The rule of every relay with a build link, vm and host mode alike. A
/// vm-mode relay carried private addresses until this rule was its own too
/// (GUEST-46 as relay-refuses-self-dial amends it).
#[test]
fn a_relay_with_a_build_link_refuses_the_private_and_local_ranges_and_the_metadata_addresses() {
    let egress = Egress {
        link: Some((Ipv4Addr::new(10, 100, 0, 0), 30)),
        allow: Vec::new(),
    };
    for addr in ["10.100.0.1", "10.100.0.3", "::ffff:10.100.0.1"] {
        assert_eq!(refused(&egress, addr), Some(Refused::Link), "{addr}");
    }
    for addr in [
        "127.0.0.1",
        "127.255.0.9",
        "0.0.0.0",
        "10.1.2.3",
        "10.100.0.4",
        "172.16.0.1",
        "172.31.255.255",
        "192.168.1.1",
        "169.254.0.1",
        "169.254.169.254",
        "100.100.100.200",
        "224.0.0.251",
        "::1",
        "::",
        "fc00::1",
        "fd12:3456::1",
        "fe80::1",
        "ff02::fb",
        "ff12::1",
        "::ffff:127.0.0.1",
        "::ffff:192.168.0.1",
    ] {
        assert_eq!(refused(&egress, addr), Some(Refused::Range), "{addr}");
        // In container mode, with no build link, nothing is refused.
        assert_eq!(refused(&Egress::default(), addr), None, "{addr}");
    }
    for addr in [
        "203.0.113.1",
        "192.0.2.53",
        "8.8.8.8",
        "100.64.0.1",
        "172.32.0.1",
        "224.0.1.1",
        "2001:db8::1",
        "ff05::1",
        "::ffff:203.0.113.1",
    ] {
        assert_eq!(refused(&egress, addr), None, "{addr}");
    }
}

#[test]
fn an_exception_opens_the_addresses_it_lists_and_never_the_build_link() {
    let egress = Egress {
        link: Some((Ipv4Addr::new(10, 100, 0, 0), 30)),
        allow: vec![
            (Ipv4Addr::new(10, 100, 0, 0), 16),
            (Ipv4Addr::new(192, 168, 7, 80), 32),
            (Ipv4Addr::new(169, 254, 169, 254), 32),
        ],
    };
    for addr in [
        "10.100.0.4",
        "10.100.255.255",
        "::ffff:10.100.1.1",
        "192.168.7.80",
        "169.254.169.254",
    ] {
        assert_eq!(refused(&egress, addr), None, "{addr}");
    }
    for addr in ["10.100.0.0", "10.100.0.2", "::ffff:10.100.0.2"] {
        assert_eq!(refused(&egress, addr), Some(Refused::Link), "{addr}");
    }
    for addr in [
        "10.99.255.255",
        "10.101.0.0",
        "192.168.7.79",
        "192.168.7.81",
        "169.254.169.253",
        "100.100.100.200",
        "127.0.0.1",
        "fd00::1",
    ] {
        assert_eq!(refused(&egress, addr), Some(Refused::Range), "{addr}");
    }
}

/// both.test resolves to 203.0.113.1 and 10.0.0.7. The resolver is at a
/// private address the rule refuses, and is asked all the same: its queries
/// are the relay's own.
#[test]
fn a_name_is_refused_for_an_unlisted_private_address_and_reached_once_it_is_listed() {
    runtime().block_on(async {
        let resolver = Ipv4Addr::new(192, 168, 9, 53);
        let mut egress = Egress {
            link: Some((Ipv4Addr::new(10, 100, 0, 0), 30)),
            allow: Vec::new(),
        };
        let (c, mut dialed, _) = connector_through(resolver, egress.clone(), None);
        assert_eq!(
            c.connect("both.test", 80, false).await.err().unwrap(),
            "both.test resolves to 10.0.0.7, which is refused: a private or local address that upstream_allow does not list"
        );
        assert!(dialed.try_recv().is_err());

        egress.allow = vec![(Ipv4Addr::new(10, 0, 0, 7), 32)];
        let (c, mut dialed, _) = connector_through(resolver, egress, None);
        c.connect("both.test", 80, false).await.unwrap();
        let (host, _, _) = dialed.recv().await.unwrap();
        assert_eq!(host, "203.0.113.1");
        c.connect("10.0.0.7", 8443, false).await.unwrap();
        let (host, port, _) = dialed.recv().await.unwrap();
        assert_eq!((host.as_str(), port), ("10.0.0.7", 8443));
    });
}

#[test]
fn every_address_inside_the_build_link_is_refused_and_a_name_that_resolves_to_one() {
    runtime().block_on(async {
        let (c, mut dialed, _) = connector(link(), None);
        for host in ["10.0.0.1", "10.0.0.200", "both.test"] {
            let err = c.connect(host, 80, false).await.err().unwrap();
            assert!(err.ends_with("which is refused"), "{host}: {err}");
        }
        assert!(dialed.try_recv().is_err());

        c.connect("[2001:db8::1]", 8080, false).await.unwrap();
        let (host, port, _) = dialed.recv().await.unwrap();
        assert_eq!((host.as_str(), port), ("2001:db8::1", 8080));

        // In container mode nothing is refused.
        let (c, mut dialed, log) = connector(Egress::default(), None);
        c.connect("both.test", 80, false).await.unwrap();
        assert_eq!(
            log.lines(),
            ["Info upstream both.test:80 at 203.0.113.1:80: HTTP"]
        );
        let (host, _, _) = dialed.recv().await.unwrap();
        assert_eq!(host, "203.0.113.1");
    });
}

#[test]
fn tls_needs_the_claims_roots_and_is_checked_against_them() {
    runtime().block_on(async {
        let (c, mut dialed, _) = connector(Egress::default(), None);
        let err = c.connect("203.0.113.9", 443, true).await.err().unwrap();
        assert_eq!(err, "the claim gave no upstream roots");
        assert!(dialed.try_recv().is_err());

        // An origin whose CA the claim's roots hold.
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let authority = Arc::new(Authority::new(clock.now(), None).unwrap());
        let roots = vec![authority.der().to_vec()];
        let origin = Interceptor::new(authority, clock, Box::new(|_| {}));
        let config = origin.server_config().unwrap();
        let (c, mut dialed, log) =
            connector(Egress::default(), Some(tls::upstream(&roots).unwrap()));
        let origin_side = tokio::spawn(async move {
            let (_, port, far) = dialed.recv().await.unwrap();
            assert_eq!(port, 443);
            let mut s = tokio_rustls::TlsAcceptor::from(config)
                .accept(far)
                .await
                .unwrap();
            assert_eq!(s.get_ref().1.server_name(), Some("origin.test"));
            let mut got = [0; 4];
            s.read_exact(&mut got).await.unwrap();
            s.write_all(b"pong").await.unwrap();
            s.flush().await.unwrap();
            got
        });
        let mut up = c.connect("origin.test", 443, true).await.unwrap();
        up.write_all(b"ping").await.unwrap();
        up.flush().await.unwrap();
        let mut got = [0; 4];
        up.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"pong");
        assert_eq!(&origin_side.await.unwrap(), b"ping");
        // The connection is logged with its handshake.
        let lines = log.lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].starts_with("Info upstream origin.test:443 at 203.0.113.1:443: TLSv1_3, group X25519MLKEM768, suite TLS13_"),
            "{}",
            lines[0]
        );
        assert!(lines[0].ends_with(", certificate verified"), "{}", lines[0]);
    });
}

#[test]
fn a_collector_name_is_reached_at_what_the_claims_resolvers_give() {
    runtime().block_on(async {
        let (tx, mut dialed) = mpsc::unbounded_channel();
        let memory: Arc<dyn Dialer> = Arc::new(Memory(tx));
        let resolver = Resolver::new(
            vec![Ipv4Addr::new(192, 0, 2, 1)],
            Arc::new(Udp),
            Arc::clone(&memory),
            1,
            Arc::new(Lines::default()),
        );
        let resolving = Resolving::new(resolver, memory);
        resolving.dial("collector.test", 8080).await.unwrap();
        let (host, port, _) = dialed.recv().await.unwrap();
        assert_eq!((host.as_str(), port), ("203.0.113.1", 8080));
        // A literal is dialled as it is, and no build-link refusal applies.
        resolving.dial("10.0.0.7", 80).await.unwrap();
        let (host, _, _) = dialed.recv().await.unwrap();
        assert_eq!(host, "10.0.0.7");
    });
}
