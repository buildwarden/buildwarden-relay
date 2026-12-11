use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use super::Resolver;
use crate::dns::{TYPE_A, query};
use crate::io::{BoxFuture, BoxStream, DatagramDialer, Datagrams, Dialer};
use crate::log::{Lines, Log};

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap()
}

/// How a resolver behaves.
#[derive(Clone)]
enum Server {
    /// It never answers.
    Silent,
    /// It answers with these addresses, truncated over UDP when set.
    Answers(Vec<IpAddr>, bool),
}

/// The test's network: the resolvers, and who was asked how.
struct Net {
    servers: HashMap<Ipv4Addr, Server>,
    asked: Mutex<Vec<(Ipv4Addr, &'static str)>>,
    log: Arc<Lines>,
}

/// The answer to `query` holding those of `addrs` of its type.
fn answer(query: &[u8], addrs: &[IpAddr], tc: bool) -> Vec<u8> {
    let qtype = u16::from_be_bytes([query[query.len() - 4], query[query.len() - 3]]);
    let records: Vec<&IpAddr> = addrs
        .iter()
        .filter(|a| a.is_ipv4() == (qtype == TYPE_A))
        .collect();
    let mut out = query[..2].to_vec();
    out.extend_from_slice(&[0x81 | if tc { 0x02 } else { 0 }, 0x80, 0, 1, 0]);
    out.push(u8::try_from(records.len()).unwrap());
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&query[12..]);
    for addr in records {
        out.extend_from_slice(&[0xc0, 0x0c]);
        out.extend_from_slice(&qtype.to_be_bytes());
        out.extend_from_slice(&[0, 1, 0, 0, 0, 60]);
        let data = match addr {
            IpAddr::V4(a) => a.octets().to_vec(),
            IpAddr::V6(a) => a.octets().to_vec(),
        };
        out.extend_from_slice(&u16::try_from(data.len()).unwrap().to_be_bytes());
        out.extend_from_slice(&data);
    }
    out
}

struct Socket {
    net: Arc<Net>,
    to: Ipv4Addr,
    pending: Mutex<Option<Vec<u8>>>,
}

impl Datagrams for Socket {
    fn recv(&self) -> BoxFuture<'_, std::io::Result<(Vec<u8>, SocketAddr)>> {
        let pending = self.pending.lock().unwrap().take();
        let from = SocketAddr::from((self.to, 53));
        Box::pin(async move {
            match pending {
                Some(answer) => Ok((answer, from)),
                None => std::future::pending().await,
            }
        })
    }

    fn send<'a>(&'a self, bytes: &'a [u8], _: SocketAddr) -> BoxFuture<'a, std::io::Result<()>> {
        self.net.asked.lock().unwrap().push((self.to, "udp"));
        if let Some(Server::Answers(addrs, tc)) = self.net.servers.get(&self.to) {
            *self.pending.lock().unwrap() = Some(answer(bytes, addrs, *tc));
        }
        Box::pin(async { Ok(()) })
    }
}

struct Udp(Arc<Net>);

impl DatagramDialer for Udp {
    fn open(&self, to: SocketAddr) -> BoxFuture<'_, std::io::Result<Box<dyn Datagrams>>> {
        let IpAddr::V4(to) = to.ip() else {
            unreachable!()
        };
        let socket = Socket {
            net: Arc::clone(&self.0),
            to,
            pending: Mutex::new(None),
        };
        Box::pin(async move { Ok(Box::new(socket) as Box<dyn Datagrams>) })
    }
}

struct Tcp(Arc<Net>);

impl Dialer for Tcp {
    fn dial<'a>(&'a self, host: &'a str, port: u16) -> BoxFuture<'a, std::io::Result<BoxStream>> {
        assert_eq!(port, 53);
        let to: Ipv4Addr = host.parse().unwrap();
        self.0.asked.lock().unwrap().push((to, "tcp"));
        let server = self.0.servers.get(&to).cloned();
        let (near, mut far) = tokio::io::duplex(1 << 16);
        tokio::spawn(async move {
            let mut len = [0; 2];
            far.read_exact(&mut len).await.unwrap();
            let mut q = vec![0; usize::from(u16::from_be_bytes(len))];
            far.read_exact(&mut q).await.unwrap();
            if let Some(Server::Answers(addrs, _)) = server {
                let a = answer(&q, &addrs, false);
                let mut out = u16::try_from(a.len()).unwrap().to_be_bytes().to_vec();
                out.extend_from_slice(&a);
                far.write_all(&out).await.unwrap();
            }
            std::future::pending::<()>().await;
        });
        Box::pin(async move { Ok(Box::new(near) as BoxStream) })
    }
}

const S1: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
const S2: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);

fn resolvers(servers: &[(Ipv4Addr, Server)]) -> (Arc<Resolver>, Arc<Net>) {
    let net = Arc::new(Net {
        servers: servers.iter().cloned().collect(),
        asked: Mutex::new(Vec::new()),
        log: Arc::default(),
    });
    let order = servers.iter().map(|(ip, _)| *ip).collect();
    let resolver = Resolver::new(
        order,
        Arc::new(Udp(Arc::clone(&net))),
        Arc::new(Tcp(Arc::clone(&net))),
        100,
        Arc::clone(&net.log) as Arc<dyn Log>,
    );
    (resolver, net)
}

fn addrs() -> Vec<IpAddr> {
    vec![
        "2001:db8::1".parse().unwrap(),
        "203.0.113.7".parse().unwrap(),
    ]
}

#[test]
fn a_lookup_asks_the_next_resolver_after_5_seconds_and_puts_ipv4_first() {
    runtime().block_on(async {
        let (resolver, net) =
            resolvers(&[(S1, Server::Silent), (S2, Server::Answers(addrs(), false))]);
        let start = tokio::time::Instant::now();
        let got = resolver.lookup("example.test").await.unwrap();
        assert_eq!(
            got,
            [
                "203.0.113.7".parse::<IpAddr>().unwrap(),
                "2001:db8::1".parse().unwrap()
            ]
        );
        // S1 had 5 s for each of A and AAAA.
        assert_eq!(start.elapsed(), Duration::from_secs(10));
        assert_eq!(
            *net.asked.lock().unwrap(),
            [(S1, "udp"), (S2, "udp"), (S1, "udp"), (S2, "udp")]
        );
        // Each timeout is logged.
        assert_eq!(
            net.log.lines(),
            ["Warn resolver 192.0.2.1 did not answer within 5 s"; 2]
        );
        assert_eq!(
            resolver.lookup("[2001:db8::2]").await.unwrap(),
            ["2001:db8::2".parse::<IpAddr>().unwrap()]
        );
        assert_eq!(
            resolver.lookup("10.0.0.1").await.unwrap(),
            ["10.0.0.1".parse::<IpAddr>().unwrap()]
        );
    });
}

#[test]
fn a_truncated_answer_is_asked_again_over_tcp() {
    runtime().block_on(async {
        let (resolver, net) = resolvers(&[(S1, Server::Answers(addrs(), true))]);
        let got = resolver.lookup("example.test").await.unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(
            *net.asked.lock().unwrap(),
            [(S1, "udp"), (S1, "tcp"), (S1, "udp"), (S1, "tcp")]
        );
    });
}

#[test]
fn a_forwarded_query_keeps_its_id_and_no_answer_is_servfail() {
    runtime().block_on(async {
        let build = query(0xbeef, "example.test", TYPE_A).unwrap();
        let (resolver, net) = resolvers(&[(S1, Server::Answers(addrs(), false))]);
        let reply = resolver.forward(&build, true).await;
        assert_eq!(reply, answer(&build, &addrs(), false));
        assert_eq!(*net.asked.lock().unwrap(), [(S1, "tcp")]);

        let (resolver, _) = resolvers(&[(S1, Server::Silent), (S2, Server::Silent)]);
        let reply = resolver.forward(&build, false).await;
        assert_eq!(&reply[..2], &[0xbe, 0xef]);
        assert_eq!(reply[3] & 0x0f, 2);
        assert!(resolver.lookup("example.test").await.is_err());
    });
}

/// The relay's port 53: what the build sends, and what it gets back.
struct Port {
    queries: tokio::sync::Mutex<mpsc::UnboundedReceiver<Vec<u8>>>,
    replies: mpsc::UnboundedSender<Vec<u8>>,
}

impl Datagrams for Port {
    fn recv(&self) -> BoxFuture<'_, std::io::Result<(Vec<u8>, SocketAddr)>> {
        Box::pin(async {
            let q = self.queries.lock().await.recv().await;
            match q {
                Some(q) => Ok((q, SocketAddr::from(([10, 0, 0, 2], 5353)))),
                None => Err(std::io::Error::other("port 53 closed")),
            }
        })
    }

    fn send<'a>(&'a self, bytes: &'a [u8], to: SocketAddr) -> BoxFuture<'a, std::io::Result<()>> {
        assert_eq!(to, SocketAddr::from(([10, 0, 0, 2], 5353)));
        let _ = self.replies.send(bytes.to_vec());
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn the_udp_server_answers_the_reserved_names_forwards_the_rest_and_ends_with_its_socket() {
    runtime().block_on(async {
        let (resolver, _) = resolvers(&[(S1, Server::Answers(addrs(), false))]);
        let (to_relay, queries) = mpsc::unbounded_channel();
        let (replies, mut from_relay) = mpsc::unbounded_channel();
        let port = Arc::new(Port {
            queries: tokio::sync::Mutex::new(queries),
            replies,
        });
        let relay = Ipv4Addr::new(10, 0, 0, 1);
        let serving = tokio::spawn(Arc::clone(&resolver).serve_udp(port, relay));

        let reserved = query(1, "artifacts", TYPE_A).unwrap();
        to_relay.send(reserved).unwrap();
        let reply = from_relay.recv().await.unwrap();
        assert_eq!(&reply[reply.len() - 4..], &relay.octets());

        let other = query(2, "example.test", TYPE_A).unwrap();
        to_relay.send(other.clone()).unwrap();
        assert_eq!(
            from_relay.recv().await.unwrap(),
            answer(&other, &addrs(), false)
        );
        drop(to_relay);
        assert_eq!(serving.await.unwrap().to_string(), "port 53 closed");
    });
}
