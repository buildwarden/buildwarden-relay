use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use super::{Platform, Segment, Services, Start, identity};
use crate::claim::endpoint::Starter;
use crate::claim::{Capture, Claim, Collector, CollectorUrl, Environment, Refusal, Trailing};
use crate::clock::{Clock, SystemClock};
use crate::http;
use crate::io::{BoxFuture, BoxStream, DatagramDialer, Datagrams, Dialer};
use crate::log::{Lines, Log};
use crate::proxy::Conn;
use crate::tls;

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap()
}

struct Memory(mpsc::UnboundedSender<DuplexStream>);

impl Dialer for Memory {
    fn dial<'a>(&'a self, _: &'a str, _: u16) -> BoxFuture<'a, std::io::Result<BoxStream>> {
        let (near, far) = tokio::io::duplex(1 << 16);
        let sent = self.0.send(far);
        Box::pin(async move {
            sent.map_err(|_| std::io::Error::other("no collector"))?;
            Ok(Box::new(near) as BoxStream)
        })
    }
}

struct NoDatagrams;

impl DatagramDialer for NoDatagrams {
    fn open(&self, _: SocketAddr) -> BoxFuture<'_, std::io::Result<Box<dyn Datagrams>>> {
        Box::pin(async { Err(std::io::Error::other("no network")) })
    }
}

/// A platform that records what it was asked, and keeps the services.
struct Fake {
    dialer: Arc<dyn Dialer>,
    refuse: bool,
    link: Option<(Ipv4Addr, u8)>,
    services: Mutex<Option<Services>>,
    log: Arc<Lines>,
}

impl Platform for Fake {
    fn configure<'a>(&'a self, _: &'a Claim) -> BoxFuture<'a, Result<Segment, Refusal>> {
        let (refuse, link) = (self.refuse, self.link);
        Box::pin(async move {
            if refuse {
                Err(Refusal::Refused("build_link: in use".into()))
            } else {
                Ok(Segment {
                    relay: Ipv4Addr::new(10, 0, 0, 1),
                    link,
                })
            }
        })
    }

    fn log(&self) -> Arc<dyn Log> {
        Arc::clone(&self.log) as Arc<dyn Log>
    }

    fn listen(&self, services: Services) -> BoxFuture<'_, Result<(), String>> {
        *self.services.lock().unwrap() = Some(services);
        Box::pin(async { Ok(()) })
    }

    fn dialer(&self) -> Arc<dyn Dialer> {
        Arc::clone(&self.dialer)
    }

    fn datagrams(&self) -> Arc<dyn DatagramDialer> {
        Arc::new(NoDatagrams)
    }

    fn clock(&self) -> Arc<dyn Clock> {
        Arc::new(SystemClock)
    }
}

fn claim() -> Claim {
    Claim {
        collector: Collector::Url(CollectorUrl {
            host: "192.0.2.80".into(),
            port: 80,
            base_path: String::new(),
        }),
        collector_token: None,
        capture: Capture::Nothing,
        upstream_roots: None,
        environment: Some(Environment {
            kind: "example".into(),
            payload: b"{\"type\":\"example\"}".to_vec(),
            metadata: vec![0xa0],
        }),
        build_link: None,
        upstream_dns: vec![Ipv4Addr::new(192, 0, 2, 53)],
        build_timeout_seconds: None,
        upstream_allow: Vec::new(),
        trailing_download_timeout: Trailing::None,
    }
}

/// The collector: each request's line, in the order they came, answered
/// 200 at once but the ledger's.
fn collector(mut streams: mpsc::UnboundedReceiver<DuplexStream>) -> Arc<Mutex<Vec<String>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        while let Some(mut s) = streams.recv().await {
            let mut buf = Vec::new();
            let request = loop {
                if let Some((request, _)) = http::read_request(&buf).unwrap() {
                    break request;
                }
                let mut chunk = [0; 4096];
                let n = s.read(&mut chunk).await.unwrap();
                buf.extend_from_slice(&chunk[..n]);
            };
            log.lock()
                .unwrap()
                .push(format!("{} {}", request.method, request.target));
            if request.target != "/v1/ledger" {
                s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                    .await
                    .unwrap();
            }
            tokio::spawn(async move {
                let mut sink = Vec::new();
                let _ = s.read_to_end(&mut sink).await;
            });
        }
    });
    seen
}

#[test]
fn a_start_opens_the_ledger_lands_the_environment_listens_then_says_ready() {
    runtime().block_on(async {
        let (tx, streams) = mpsc::unbounded_channel();
        let seen = collector(streams);
        let platform = Arc::new(Fake {
            dialer: Arc::new(Memory(tx)),
            refuse: false,
            link: None,
            services: Mutex::new(None),
            log: Arc::default(),
        });
        let start = Start::new(Arc::clone(&platform) as Arc<dyn Platform>);
        let reply = start.start(claim(), None).await.unwrap();
        assert_eq!(
            *seen.lock().unwrap(),
            ["PUT /v1/ledger", "PUT /v1/environment", "POST /v1/ready"]
        );
        let reply = String::from_utf8(reply).unwrap();
        assert!(
            reply.starts_with("{\"ca_cert\":\"-----BEGIN CERTIFICATE-----\\n"),
            "{reply}"
        );
        let key = reply.rsplit_once("\"ledger_public_key\":\"").unwrap().1;
        assert_eq!(key.len(), 64 + 2, "{key}");

        // The log says how the claim was read, and holds no token.
        let lines = platform.log.lines();
        assert_eq!(
            lines[..6],
            [
                "Info claimed: collector 192.0.2.80:80, capture none",
                "Info resolvers from the claim: 192.0.2.53",
                "Info upstream TLS off (upstream_ca_certs null)",
                "Info relay address 10.0.0.1, build link none",
                "Info upstream exceptions: none",
                "Info wait at completion: none",
            ]
        );
        // The line names both algorithms, as tls.rs chooses them; that they
        // are the certificates' own is tls's test.
        assert!(
            lines[6].starts_with(&format!(
                "Info CA: {}, leaves {}, valid ",
                tls::CA_KEY_ALGORITHM,
                tls::LEAF_KEY_ALGORITHM
            )),
            "{}",
            lines[6]
        );
        assert_eq!(lines.len(), 7);

        // The services answer: the control plane's health.
        let services = platform.services.lock().unwrap().take().unwrap();
        assert_eq!(services.relay, Ipv4Addr::new(10, 0, 0, 1));
        let (mut near, far) = tokio::io::duplex(1 << 16);
        let control = Arc::clone(&services.control);
        tokio::spawn(async move { control.serve(&mut Conn::new(Box::new(far))).await });
        near.write_all(b"GET /health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut got = Vec::new();
        near.read_to_end(&mut got).await.unwrap();
        assert!(got.ends_with(b"\r\n\r\nok"));
    });
}

#[test]
fn the_log_names_the_wait_the_claim_gave() {
    runtime().block_on(async {
        for (trailing, want) in [
            (Trailing::Seconds(30), "Info wait at completion: up to 30s"),
            (
                Trailing::Unlimited,
                "Info wait at completion: until every exchange in progress has ended",
            ),
        ] {
            let (tx, streams) = mpsc::unbounded_channel();
            let _seen = collector(streams);
            let platform = Arc::new(Fake {
                dialer: Arc::new(Memory(tx)),
                refuse: false,
                link: None,
                services: Mutex::new(None),
                log: Arc::default(),
            });
            let mut claim = claim();
            claim.trailing_download_timeout = trailing;
            Start::new(Arc::clone(&platform) as Arc<dyn Platform>)
                .start(claim, None)
                .await
                .unwrap();
            assert_eq!(platform.log.lines()[5], want);
        }
    });
}

/// The refused ranges are for the build's connections alone: a relay whose
/// build link has it refuse 10.1.2.3 still reaches its collector there, with
/// no exception for it. The log names the exceptions the claim gave.
#[test]
fn a_collector_url_at_a_private_address_needs_no_exception() {
    runtime().block_on(async {
        let (tx, streams) = mpsc::unbounded_channel();
        let seen = collector(streams);
        let platform = Arc::new(Fake {
            dialer: Arc::new(Memory(tx)),
            refuse: false,
            link: Some((Ipv4Addr::new(10, 0, 0, 0), 30)),
            services: Mutex::new(None),
            log: Arc::default(),
        });
        let mut claim = claim();
        claim.collector = Collector::Url(CollectorUrl {
            host: "10.1.2.3".into(),
            port: 80,
            base_path: String::new(),
        });
        claim.upstream_allow = vec![
            (Ipv4Addr::new(10, 20, 0, 80), 32),
            (Ipv4Addr::new(192, 168, 7, 0), 24),
        ];
        Start::new(Arc::clone(&platform) as Arc<dyn Platform>)
            .start(claim, None)
            .await
            .unwrap();
        assert_eq!(seen.lock().unwrap().len(), 3);
        let lines = platform.log.lines();
        assert_eq!(
            lines[3..5],
            [
                "Info relay address 10.0.0.1, build link 10.0.0.0/30",
                "Info upstream exceptions: 10.20.0.80, 192.168.7.0/24",
            ]
        );
    });
}

#[test]
fn a_platform_refusal_is_a_400_and_nothing_reaches_the_collector() {
    runtime().block_on(async {
        let (tx, streams) = mpsc::unbounded_channel();
        let seen = collector(streams);
        let platform = Arc::new(Fake {
            dialer: Arc::new(Memory(tx)),
            refuse: true,
            link: None,
            services: Mutex::new(None),
            log: Arc::default(),
        });
        let start = Start::new(platform);
        let err = start.start(claim(), None).await.err().unwrap();
        assert_eq!(err, Refusal::Refused("build_link: in use".into()));
        tokio::task::yield_now().await;
        assert!(seen.lock().unwrap().is_empty());

        // A tunnel claim with no tunnel cannot start.
        let (tx, _streams) = mpsc::unbounded_channel();
        let platform = Arc::new(Fake {
            dialer: Arc::new(Memory(tx)),
            refuse: false,
            link: None,
            services: Mutex::new(None),
            log: Arc::default(),
        });
        let mut tunnelled = claim();
        tunnelled.collector = Collector::Tunnel;
        let err = Start::new(platform)
            .start(tunnelled, None)
            .await
            .err()
            .unwrap();
        assert!(matches!(err, Refusal::StartFailed(_)), "{err:?}");
    });
}

#[test]
fn the_identity_reply_escapes_the_pem() {
    assert_eq!(
        identity("-----A-----\nB\n", "ab"),
        b"{\"ca_cert\":\"-----A-----\\nB\\n\",\"ledger_public_key\":\"ab\"}"
    );
}
