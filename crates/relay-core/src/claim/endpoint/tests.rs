use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use super::{CLAIM_TIME, Ended, Endpoint, Starter};
use crate::claim::{Claim, Mode, Refusal};
use crate::collector::tunnel::Tunnel;
use crate::io::{BoxFuture, BoxStream, Listener};
use crate::log::{Lines, Log};

/// A listener whose streams the test opens.
struct Memory(tokio::sync::Mutex<mpsc::UnboundedReceiver<BoxStream>>);

impl Listener for Memory {
    fn accept(&self) -> BoxFuture<'_, std::io::Result<BoxStream>> {
        Box::pin(async move {
            let stream = self.0.lock().await.recv().await;
            stream.ok_or_else(|| std::io::Error::other("closed"))
        })
    }
}

/// A starter answering from a script, keeping the claims it was given.
#[derive(Default)]
struct Script {
    answers: Mutex<Vec<Result<Vec<u8>, Refusal>>>,
    started: Mutex<Vec<(Claim, bool)>>,
    hold: Option<Duration>,
}

impl Starter for Script {
    fn start(
        &self,
        claim: Claim,
        tunnel: Option<Arc<Tunnel>>,
    ) -> BoxFuture<'_, Result<Vec<u8>, Refusal>> {
        Box::pin(async move {
            if let Some(hold) = self.hold {
                tokio::time::sleep(hold).await;
            }
            self.started.lock().unwrap().push((claim, tunnel.is_some()));
            self.answers
                .lock()
                .unwrap()
                .pop()
                .unwrap_or(Ok(b"{\"ca_cert\":\"x\"}".to_vec()))
        })
    }
}

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap()
}

const CLAIM: &str = r#"{"collector_url":"http://collector.test","upstream_ca_certs":null,"upstream_dns":["10.0.0.53"]}"#;

struct Relay {
    connect: mpsc::UnboundedSender<BoxStream>,
    served: tokio::task::JoinHandle<std::io::Result<Ended>>,
    starter: Arc<Script>,
    log: Arc<Lines>,
}

fn relay(starter: Script) -> Relay {
    let (connect, accepted) = mpsc::unbounded_channel();
    let log = Arc::new(Lines::default());
    let endpoint = Endpoint::new(
        Mode::Container,
        "tok".into(),
        Arc::clone(&log) as Arc<dyn Log>,
    );
    let starter = Arc::new(starter);
    let s: Arc<dyn Starter> = starter.clone();
    let served = tokio::spawn(async move {
        let listener = Memory(tokio::sync::Mutex::new(accepted));
        endpoint.serve(&listener, s).await
    });
    Relay {
        connect,
        served,
        starter,
        log,
    }
}

impl Relay {
    fn open(&self) -> DuplexStream {
        let (near, far) = tokio::io::duplex(1 << 20);
        self.connect.send(Box::new(far)).unwrap();
        near
    }

    /// A connection whose relay end's writes return a second after the
    /// test's end can read their bytes.
    fn open_slow(&self) -> DuplexStream {
        let (near, far) = tokio::io::duplex(1 << 20);
        self.connect
            .send(Box::new(SlowWrites {
                inner: far,
                wrote: None,
            }))
            .unwrap();
        near
    }

    /// Sends `request` on a new connection and reads the reply to its end.
    async fn ask(&self, request: &[u8]) -> String {
        let mut s = self.open();
        s.write_all(request).await.unwrap();
        let mut got = Vec::new();
        s.read_to_end(&mut got).await.unwrap();
        String::from_utf8(got).unwrap()
    }
}

fn post(path: &str, auth: &str, body: &str) -> Vec<u8> {
    format!(
        "POST {path} HTTP/1.1\r\nHost: relay\r\n{auth}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

const AUTH: &str = "Authorization: Bearer tok\r\n";

fn status(reply: &str) -> (&str, &str) {
    let code = reply.get(9..12).unwrap_or_default();
    let body = reply.split("\r\n\r\n").nth(1).unwrap_or_default();
    (code, body)
}

#[test]
fn the_method_is_looked_at_before_the_token_and_the_token_exactly() {
    runtime().block_on(async {
        let relay = relay(Script::default());
        let got = relay
            .ask(b"GET /v1/claim HTTP/1.1\r\nHost: r\r\n\r\n")
            .await;
        assert_eq!(status(&got), ("405", "POST only\n"));
        assert!(got.contains("Content-Type: text/plain"));
        for auth in [
            "",
            "Authorization: tok\r\n",
            "Authorization: bearer tok\r\n",
            "Authorization: Bearer  tok\r\n",
            "Authorization: Bearer tok2\r\n",
            "Authorization: Bearer to\r\n",
        ] {
            let got = relay.ask(&post("/v1/claim", auth, CLAIM)).await;
            assert_eq!(status(&got), ("401", "unauthorized\n"), "{auth:?}");
        }
        assert_eq!(
            status(&relay.ask(&post("/v1/other", AUTH, "")).await).0,
            "404"
        );
        // A 401 consumed nothing (CLAIM-7).
        let got = relay.ask(&post("/v1/claim", AUTH, CLAIM)).await;
        assert_eq!(status(&got), ("200", "{\"ca_cert\":\"x\"}"));
        assert!(got.contains("Content-Type: application/json"));
        assert_eq!(relay.served.await.unwrap().unwrap(), Ended::Claimed);
        let started = relay.starter.started.lock().unwrap();
        assert_eq!(started.len(), 1);
        assert!(!started[0].1);
    });
}

#[test]
fn a_400_leaves_the_relay_claimable_and_a_500_spends_it() {
    runtime().block_on(async {
        let script = Script {
            answers: Mutex::new(vec![
                Err(Refusal::StartFailed("collector: no".into())),
                Err(Refusal::Refused(
                    "--build-if=eth0 holds no IPv4 address".into(),
                )),
            ]),
            ..Script::default()
        };
        let relay = relay(script);
        let got = relay.ask(&post("/v1/claim", AUTH, "{}")).await;
        assert_eq!(status(&got).0, "400");
        assert!(status(&got).1.starts_with("invalid claim: "));
        let got = relay.ask(&post("/v1/claim", AUTH, CLAIM)).await;
        assert_eq!(
            status(&got),
            (
                "400",
                "claim refused: --build-if=eth0 holds no IPv4 address\n"
            )
        );
        let got = relay.ask(&post("/v1/claim", AUTH, CLAIM)).await;
        assert_eq!(status(&got), ("500", "relay start failed: collector: no\n"));
        // Each refusal is logged with its reason.
        let lines = relay.log.lines();
        assert!(
            lines[0].starts_with("Warn claim request refused: 400 invalid claim: "),
            "{lines:?}"
        );
        assert_eq!(
            lines[1..],
            [
                "Warn claim request refused: 400 claim refused: --build-if=eth0 holds no IPv4 address",
                "Error claim request refused: 500 relay start failed: collector: no",
            ]
        );
        assert_eq!(
            relay.served.await.unwrap().unwrap(),
            Ended::Spent("collector: no".into())
        );
    });
}

/// A stream whose writes reach the peer at once and return a second later,
/// as a socket's do when the writer is preempted after the write.
struct SlowWrites {
    inner: DuplexStream,
    wrote: Option<(usize, std::pin::Pin<Box<tokio::time::Sleep>>)>,
}

impl tokio::io::AsyncRead for SlowWrites {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl tokio::io::AsyncWrite for SlowWrites {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        if self.wrote.is_none() {
            let n = std::task::ready!(std::pin::Pin::new(&mut self.inner).poll_write(cx, buf))?;
            self.wrote = Some((n, Box::pin(tokio::time::sleep(Duration::from_secs(1)))));
        }
        let Some((n, sleep)) = self.wrote.as_mut() else {
            return std::task::Poll::Pending;
        };
        std::task::ready!(sleep.as_mut().poll(cx));
        let n = *n;
        self.wrote = None;
        std::task::Poll::Ready(Ok(n))
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[test]
fn a_claim_sent_as_soon_as_a_400_is_read_is_not_409() {
    runtime().block_on(async {
        let relay = relay(Script::default());
        let mut first = relay.open_slow();
        first
            .write_all(&post("/v1/claim", AUTH, "{}"))
            .await
            .unwrap();
        let mut got = Vec::new();
        let mut buf = [0; 512];
        while !String::from_utf8_lossy(&got).ends_with('\n') {
            let n = first.read(&mut buf).await.unwrap();
            assert_ne!(n, 0, "the connection closed before its reply");
            got.extend_from_slice(&buf[..n]);
        }
        assert_eq!(status(&String::from_utf8(got).unwrap()).0, "400");
        // The refused claim's write has not returned yet.
        let got = relay.ask(&post("/v1/claim", AUTH, "{}")).await;
        assert_eq!(status(&got).0, "400", "{got}");
    });
}

#[test]
fn a_claim_while_another_is_processed_is_409() {
    runtime().block_on(async {
        let relay = relay(Script {
            hold: Some(Duration::from_secs(5)),
            ..Script::default()
        });
        let mut first = relay.open();
        first
            .write_all(&post("/v1/claim", AUTH, CLAIM))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        let got = relay.ask(&post("/v1/claim", AUTH, CLAIM)).await;
        assert_eq!(status(&got), ("409", "already claimed\n"));
        let got = relay.ask(&post("/v1/tunnel", AUTH, "")).await;
        assert_eq!(status(&got), ("409", "tunnel already open\n"));
        let mut reply = Vec::new();
        first.read_to_end(&mut reply).await.unwrap();
        assert_eq!(status(&String::from_utf8(reply).unwrap()).0, "200");
    });
}

#[test]
fn a_stalled_claim_is_refused_after_30_seconds_and_the_relay_stays_claimable() {
    runtime().block_on(async {
        let relay = relay(Script::default());
        let mut stalled = relay.open();
        let request = post("/v1/claim", AUTH, CLAIM);
        stalled
            .write_all(&request[..request.len() - 5])
            .await
            .unwrap();
        let start = tokio::time::Instant::now();
        let mut reply = Vec::new();
        stalled.read_to_end(&mut reply).await.unwrap();
        assert_eq!(start.elapsed(), CLAIM_TIME);
        assert_eq!(
            status(&String::from_utf8(reply).unwrap()),
            ("400", "invalid claim: not received in time\n")
        );
        let got = relay.ask(&post("/v1/claim", AUTH, CLAIM)).await;
        assert_eq!(status(&got).0, "200");
    });
}

#[test]
fn a_body_over_16_mib_is_refused() {
    runtime().block_on(async {
        let relay = relay(Script::default());
        let request = format!(
            "POST /v1/claim HTTP/1.1\r\nHost: r\r\n{AUTH}Content-Length: {}\r\n\r\n",
            (16 << 20) + 1
        );
        let got = relay.ask(request.as_bytes()).await;
        assert_eq!(
            status(&got),
            ("400", "invalid claim: the body is over 16 MiB\n")
        );
    });
}

#[test]
fn a_tunnel_needs_its_upgrade_and_is_taken_once() {
    runtime().block_on(async {
        let relay = relay(Script::default());
        let got = relay.ask(&post("/v1/tunnel", AUTH, "")).await;
        assert_eq!(
            status(&got),
            ("400", "invalid claim: not a tunnel upgrade\n")
        );

        let mut tunnel = relay.open();
        tunnel
            .write_all(
                b"POST /v1/tunnel HTTP/1.1\r\nHost: r\r\nAuthorization: Bearer tok\r\nConnection: Upgrade\r\nUpgrade: warden-tunnel\r\nContent-Length: 0\r\n\r\n",
            )
            .await
            .unwrap();
        let head = b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: warden-tunnel\r\n\r\n";
        let mut got = vec![0; head.len()];
        tunnel.read_exact(&mut got).await.unwrap();
        assert_eq!(got, head);
        // The relay is the HTTP/2 client: its preface comes next.
        let mut preface = [0; 24];
        tunnel.read_exact(&mut preface).await.unwrap();
        assert_eq!(&preface, b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
        let server = tokio::spawn(async move {
            let mut connection = h2::server::Builder::new()
                .handshake::<_, bytes::Bytes>(Prefaced(tunnel, true))
                .await
                .unwrap();
            connection.accept().await
        });

        let again = relay.ask(&post("/v1/tunnel", AUTH, "")).await;
        assert_eq!(status(&again), ("409", "tunnel already open\n"));
        let claim = CLAIM.replace("http://collector.test", "http://collector.tunnel");
        let got = relay.ask(&post("/v1/claim", AUTH, &claim)).await;
        assert_eq!(status(&got).0, "200");
        assert!(relay.starter.started.lock().unwrap()[0].1);
        server.abort();
    });
}

/// The test's end of a tunnel whose preface the test has already read: it
/// is given back to the HTTP/2 server first.
struct Prefaced(DuplexStream, bool);

impl tokio::io::AsyncRead for Prefaced {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        if self.1 {
            self.1 = false;
            buf.put_slice(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
            return std::task::Poll::Ready(Ok(()));
        }
        std::pin::Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl tokio::io::AsyncWrite for Prefaced {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_shutdown(cx)
    }
}
