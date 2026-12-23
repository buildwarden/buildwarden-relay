use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use super::{Connector, Egress, Resolving};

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
struct Dns(Mutex<Option<Vec<u8>>>);

impl Datagrams for Dns {
    fn recv(&self) -> BoxFuture<'_, std::io::Result<(Vec<u8>, SocketAddr)>> {
        let answer = self.0.lock().unwrap().take();
        Box::pin(async move {
            match answer {
                Some(a) => Ok((a, SocketAddr::from(([192, 0, 2, 1], 53)))),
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
        *self.0.lock().unwrap() = Some(out);
        Box::pin(async { Ok(()) })
    }
}

struct Udp;

impl DatagramDialer for Udp {
    fn open(&self, _: SocketAddr) -> BoxFuture<'_, std::io::Result<Box<dyn Datagrams>>> {
        Box::pin(async { Ok(Box::new(Dns(Mutex::new(None))) as Box<dyn Datagrams>) })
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
    let (tx, streams) = mpsc::unbounded_channel();
    let memory: Arc<dyn Dialer> = Arc::new(Memory(tx));
    let resolver = Resolver::new(
        vec![Ipv4Addr::new(192, 0, 2, 1)],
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
        frames: false,
    }
}

#[test]
fn a_frame_link_refuses_the_host_s_own_ranges_and_the_metadata_addresses() {
    let frames = Egress {
        link: Some((Ipv4Addr::new(10, 100, 0, 0), 30)),
        frames: true,
    };
    for refused in [
        "10.100.0.1",
        "127.0.0.1",
        "127.255.0.9",
        "0.0.0.0",
        "10.1.2.3",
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
        let addr: IpAddr = refused.parse().unwrap();
        assert!(frames.refuses(addr), "{refused}");
        assert!(
            !link().refuses(addr) || refused.starts_with("10."),
            "{refused} on an ip link"
        );
    }
    for allowed in [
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
        assert!(!frames.refuses(allowed.parse().unwrap()), "{allowed}");
    }
}

/// The unikernel's case: its build link carries frames, but its upstream
/// network is a VM's own, where a private address is an ordinary one.
#[test]
fn a_vm_mode_relay_on_frames_refuses_the_build_link_s_prefix_and_no_private_address() {
    let unikernel = Egress {
        link: Some((Ipv4Addr::new(10, 100, 0, 0), 24)),
        frames: false,
    };
    for refused in ["10.100.0.1", "10.100.0.255"] {
        assert!(unikernel.refuses(refused.parse().unwrap()), "{refused}");
    }
    for allowed in ["10.100.1.1", "10.1.2.3", "172.16.0.1", "192.168.1.1"] {
        assert!(!unikernel.refuses(allowed.parse().unwrap()), "{allowed}");
    }
}

#[test]
fn every_address_inside_the_build_link_is_refused_and_a_name_that_resolves_to_one() {
    runtime().block_on(async {
        let (c, mut dialed, _) = connector(link(), None);
        for host in ["10.0.0.1", "10.0.0.200", "both.test"] {
            let err = c.connect(host, 80, false).await.err().unwrap();
            assert!(err.contains("is refused"), "{host}: {err}");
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
        assert!(!Egress::default().refuses(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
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
