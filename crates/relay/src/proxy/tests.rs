use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::runtime::Runtime;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::{
    Activity, Complete, Conn, Gates, Guest, MAX_ARTIFACT, Proxy, Target, Upstream, target,
};
use crate::claim::Capture;
use crate::collector::{Client, Http1};
use crate::http::{self, Chunked, HeaderBlock};
use crate::io::{BoxFuture, BoxStream, Dialer};
use crate::ledger::writer::{FailClosed, Writer};
use crate::ledger::{self, Hasher, Kind, Ledger, Metadata, Payload};
use crate::log::{Lines, Log};

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap()
}

/// A dialer or an upstream whose every stream's other end goes to the test.
struct Memory<T>(mpsc::UnboundedSender<T>);

impl Dialer for Memory<DuplexStream> {
    fn dial<'a>(&'a self, _: &'a str, _: u16) -> BoxFuture<'a, std::io::Result<BoxStream>> {
        let (near, far) = tokio::io::duplex(1 << 16);
        let sent = self.0.send(far);
        Box::pin(async move {
            sent.map_err(|_| std::io::Error::other("no collector"))?;
            Ok(Box::new(near) as BoxStream)
        })
    }
}

/// Where the proxy connected, and the far end of the connection.
type Dialed = (Target, DuplexStream);

impl Upstream for Memory<Dialed> {
    fn connect<'a>(
        &'a self,
        host: &'a str,
        port: u16,
        tls: bool,
    ) -> BoxFuture<'a, Result<BoxStream, String>> {
        let (near, far) = tokio::io::duplex(1 << 16);
        let place = Target {
            tls,
            host: host.to_owned(),
            routed: host.to_owned(),
            port,
            path: String::new(),
            url: String::new(),
            authority: None,
        };
        let sent = self.0.send((place, far));
        Box::pin(async move {
            if host == "unreachable.test" {
                return Err("refused".to_owned());
            }
            sent.map_err(|_| "no upstream".to_owned())?;
            Ok(Box::new(near) as BoxStream)
        })
    }
}

#[derive(Default)]
struct Count(AtomicUsize);

impl Activity for Count {
    fn touch(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// Reads a chunked request body from the collector's side.
async fn collect(mut s: DuplexStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0; 4096];
    let len = loop {
        if let Some((_, len)) = http::read_request(&buf).unwrap() {
            break len;
        }
        let n = s.read(&mut chunk).await.unwrap();
        buf.extend_from_slice(&chunk[..n]);
    };
    buf.drain(..len);
    let mut body = Vec::new();
    let mut decoder = Chunked::new();
    loop {
        let progress = decoder.decode(&buf, &mut body).unwrap();
        buf.drain(..progress.consumed);
        if progress.end.is_some() {
            break;
        }
        let n = s.read(&mut chunk).await.unwrap();
        assert!(n > 0, "the ledger ended early");
        buf.extend_from_slice(&chunk[..n]);
    }
    s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
        .await
        .unwrap();
    body
}

/// Each completion asked for.
#[derive(Default)]
struct Done(Mutex<Vec<(i64, Option<String>)>>);

impl Complete for Done {
    fn complete(&self, code: i64, error: Option<String>) -> BoxFuture<'_, ()> {
        self.0.lock().unwrap().push((code, error));
        Box::pin(async {})
    }
}

struct Harness {
    proxy: Arc<Proxy>,
    writer: Writer,
    gates: Arc<Gates>,
    activity: Arc<Count>,
    done: Arc<Done>,
    upstreams: mpsc::UnboundedReceiver<Dialed>,
    /// The collector's end of each request but the ledger's.
    inputs: mpsc::UnboundedReceiver<DuplexStream>,
    collector: JoinHandle<Vec<u8>>,
    /// The relay's log.
    log: Arc<Lines>,
}

fn key() -> Box<dyn ledger::Signer> {
    ledger::signer("ed25519-sha512", &[7; 32]).unwrap()
}

async fn harness() -> Harness {
    harness_with(MAX_ARTIFACT).await
}

async fn harness_with(artifact_limit: u64) -> Harness {
    harness_capturing(artifact_limit, Capture::Nothing).await
}

async fn harness_capturing(artifact_limit: u64, capture: Capture) -> Harness {
    harness_full(artifact_limit, capture, None).await
}

/// A harness whose collector hands the ledger's stream to the test, which
/// resets it by dropping it.
async fn harness_resettable() -> (Harness, oneshot::Receiver<DuplexStream>) {
    let (tx, rx) = oneshot::channel();
    (
        harness_full(MAX_ARTIFACT, Capture::Nothing, Some(tx)).await,
        rx,
    )
}

async fn harness_full(
    artifact_limit: u64,
    capture: Capture,
    hand_ledger: Option<oneshot::Sender<DuplexStream>>,
) -> Harness {
    let (tx, mut streams) = mpsc::unbounded_channel();
    let transport = Http1::new(Arc::new(Memory(tx)), "collector".into(), 80, String::new());
    let log = Arc::new(Lines::default());
    let client = Client::new(Arc::new(transport), None, Arc::clone(&log) as Arc<dyn Log>);
    let (to_test, inputs) = mpsc::unbounded_channel();
    let collector = tokio::spawn(async move {
        let ledger = streams.recv().await.unwrap();
        tokio::spawn(async move {
            while let Some(s) = streams.recv().await {
                let _ = to_test.send(s);
            }
        });
        match hand_ledger {
            Some(to_test) => {
                let _ = to_test.send(ledger);
                Vec::new()
            }
            None => collect(ledger).await,
        }
    });
    let failed = Arc::new(FailClosed::default());
    let upload = client.upload("/v1/ledger", false).await.unwrap();
    let (l, header) = Ledger::start(key(), None);
    let writer = Writer::start(
        l,
        header,
        upload,
        Arc::clone(&failed),
        Arc::new(Lines::default()),
    );
    let gates = Gates::new(failed);
    let (tx, upstreams) = mpsc::unbounded_channel();
    let activity = Arc::new(Count::default());
    let done = Arc::new(Done::default());
    let guest = Guest {
        client,
        ca_pem: b"-----PEM-----\n".to_vec(),
        ca_crl: vec![0x30, 0x00],
        ca_jks: b"jks-bytes".to_vec(),
        ca_p12: b"p12-bytes".to_vec(),
        complete: Arc::clone(&done) as Arc<dyn Complete>,
        artifact_limit,
    };
    let proxy = Proxy::new(
        writer.clone(),
        Arc::clone(&gates),
        Arc::new(Memory(tx)),
        Arc::clone(&activity) as Arc<dyn Activity>,
        guest,
        capture,
    );
    Harness {
        proxy: Arc::new(proxy),
        writer,
        gates,
        activity,
        done,
        upstreams,
        inputs,
        collector,
        log,
    }
}

impl Harness {
    /// A build connection served by the proxy: the build's end.
    fn connect(&self, sni: Option<&'static str>) -> (DuplexStream, JoinHandle<()>) {
        self.connect_holding(sni, 1 << 16)
    }

    /// As [`Harness::connect`], over a connection that takes no more than
    /// `room` bytes the build has not read.
    fn connect_holding(
        &self,
        sni: Option<&'static str>,
        room: usize,
    ) -> (DuplexStream, JoinHandle<()>) {
        let (near, far) = tokio::io::duplex(room);
        let proxy = Arc::clone(&self.proxy);
        let served = tokio::spawn(async move {
            let mut conn = Conn::new(Box::new(far));
            proxy.serve(&mut conn, sni).await;
        });
        (near, served)
    }

    /// The ledger's body, once finished.
    async fn ledger(self) -> Vec<u8> {
        drop(self.proxy);
        self.writer.finish().await.unwrap();
        self.collector.await.unwrap()
    }
}

/// Resets the ledger's stream at the collector's end, and waits for the
/// relay to fail closed.
async fn reset(h: &Harness, ledger: oneshot::Receiver<DuplexStream>) {
    drop(ledger.await.unwrap());
    let failed = tokio::time::timeout(Duration::from_secs(5), h.gates.failed.failed());
    failed.await.expect("the relay did not see the reset");
    assert_eq!(h.gates.refusal(), Some("ledger unavailable"));
}

/// What `work` gives, which must come within a minute: `what` names it.
async fn within<T>(what: &str, work: impl Future<Output = T>) -> T {
    let given = tokio::time::timeout(Duration::from_secs(60), work).await;
    given.unwrap_or_else(|_| panic!("{what} did not come"))
}

/// Reads to the end of a build connection the relay must end.
async fn ended(build: &mut DuplexStream) -> Vec<u8> {
    within("the build connection's end", read_all(build)).await
}

/// Reads exactly `n` bytes.
async fn read_n(s: &mut DuplexStream, n: usize) -> Vec<u8> {
    let mut out = vec![0; n];
    s.read_exact(&mut out).await.unwrap();
    out
}

/// Reads to the stream's end.
async fn read_all(s: &mut DuplexStream) -> Vec<u8> {
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    out
}

fn hashed(bytes: &[u8]) -> Hasher {
    let mut h = Hasher::new();
    h.update(bytes);
    h
}

fn headers(block: &[u8], response: bool) -> Metadata {
    let fields = if response {
        http::read_response(block).unwrap().unwrap().0.fields
    } else {
        http::read_request(block).unwrap().unwrap().0.fields
    };
    Metadata::http_headers_of(&fields)
}

fn trailer(block: &[u8]) -> Metadata {
    Metadata::http_headers_of(&http::trailer_fields(&HeaderBlock::from_bytes(
        block.to_vec(),
    )))
}

/// A record the proxy is expected to write.
enum Step<'a> {
    Open(&'a str, &'a str, &'a str),
    Out(&'a [u8], Metadata),
    In(&'a [u8], Metadata),
    Close(&'a [u8], u16),
    /// An artifact stored: its body and name.
    Artifact(&'a [u8], &'a str),
    /// An exchange closed with no body: a refused artifact (N25).
    Refused(u16),
}

/// The ledger the steps make, from the same key.
fn expected(steps: &[Step<'_>]) -> Vec<u8> {
    let (mut l, mut out) = Ledger::start(key(), None);
    let mut channel = None;
    for step in steps {
        let (kind, payload, meta) = match step {
            Step::Open(method, url, protocol) => {
                let (c, bytes) = l.open(Some(&Metadata::http_open(method, url, protocol)));
                channel = Some(c);
                out.extend(bytes);
                continue;
            }
            Step::Out(b, m) => (Kind::Checkpoint, Payload::outbound(hashed(b)), m.clone()),
            Step::In(b, m) => (Kind::Checkpoint, Payload::inbound(hashed(b)), m.clone()),
            Step::Close(b, s) => (
                Kind::Close,
                Payload::inbound(hashed(b)),
                Metadata::http_body(Some(*s)),
            ),
            Step::Artifact(b, name) => (
                Kind::Artifact,
                Payload::outbound(hashed(b)),
                Metadata::artifact(name),
            ),
            Step::Refused(s) => (Kind::Close, Payload::NONE, Metadata::http_body(Some(*s))),
        };
        out.extend(l.record(kind, channel.as_ref().unwrap(), &payload, Some(&meta)));
    }
    out
}

/// Reads one request's head at the upstream's end.
async fn upstream_head(s: &mut DuplexStream, buf: &mut Vec<u8>) -> Vec<u8> {
    loop {
        if let Some((_, len)) = http::read_request(buf).unwrap() {
            return buf.drain(..len).collect();
        }
        let mut chunk = [0; 4096];
        let n = s.read(&mut chunk).await.unwrap();
        assert!(n > 0, "the request ended in its head");
        buf.extend_from_slice(&chunk[..n]);
    }
}

#[test]
fn a_kept_alive_connection_records_each_exchange_and_reuses_its_upstream() {
    runtime().block_on(async {
        let mut h = harness().await;
        let (mut build, served) = h.connect(None);
        let req = b"GET /a?b HTTP/1.1\r\nHost: example.test:8080\r\nAccept: */*\r\n\r\n";
        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nX-Up: 1\r\n\r\n";

        build.write_all(req).await.unwrap();
        let (place, mut up) = h.upstreams.recv().await.unwrap();
        assert_eq!(
            (place.host.as_str(), place.port, place.tls),
            ("example.test", 8080, false)
        );
        let mut buf = Vec::new();
        assert_eq!(upstream_head(&mut up, &mut buf).await, req);
        up.write_all(resp).await.unwrap();
        up.write_all(b"hello").await.unwrap();
        let got = read_n(&mut build, resp.len() + 5).await;
        assert_eq!(&got[..resp.len()], resp);

        // The second request goes over the same upstream connection.
        build.write_all(req).await.unwrap();
        assert_eq!(upstream_head(&mut up, &mut buf).await, req);
        up.write_all(resp).await.unwrap();
        up.write_all(b"world").await.unwrap();
        let got = read_n(&mut build, resp.len() + 5).await;
        assert_eq!(&got[resp.len()..], b"world");
        drop(build);
        served.await.unwrap();
        assert!(
            h.upstreams.try_recv().is_err(),
            "a second upstream was opened"
        );
        assert_eq!(h.activity.0.load(Ordering::SeqCst), 2);

        let url = "http://example.test:8080/a?b";
        let exchange = |body: &'static [u8]| {
            [
                Step::Open("GET", url, "HTTP/1.1"),
                Step::Out(req, headers(req, false)),
                Step::In(resp, headers(resp, true)),
                Step::Close(body, 200),
            ]
        };
        let mut steps: Vec<Step<'_>> = exchange(b"hello").into();
        steps.extend(exchange(b"world"));
        assert_eq!(h.ledger().await, expected(&steps));
    });
}

#[test]
fn an_upstream_connection_the_origin_closed_while_kept_is_not_reused() {
    runtime().block_on(async {
        let mut h = harness().await;
        let (mut build, served) = h.connect(None);
        let req = b"GET /a HTTP/1.1\r\nHost: example.test\r\n\r\n";
        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n";

        build.write_all(req).await.unwrap();
        let (_, mut first) = h.upstreams.recv().await.unwrap();
        let mut buf = Vec::new();
        assert_eq!(upstream_head(&mut first, &mut buf).await, req);
        first.write_all(resp).await.unwrap();
        first.write_all(b"ok").await.unwrap();
        assert_eq!(
            read_n(&mut build, resp.len() + 2).await.len(),
            resp.len() + 2
        );

        // The origin closes the connection while the relay keeps it (its
        // keep-alive timeout): a write would still be taken.
        first.shutdown().await.unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
        build.write_all(req).await.unwrap();
        let (_, mut second) = within("a new upstream", h.upstreams.recv()).await.unwrap();
        let mut buf = Vec::new();
        assert_eq!(upstream_head(&mut second, &mut buf).await, req);
        second.write_all(resp).await.unwrap();
        second.write_all(b"ok").await.unwrap();
        let got = read_n(&mut build, resp.len() + 2).await;
        assert_eq!(&got[..resp.len()], resp);
        drop(build);
        served.await.unwrap();
        // Nothing was sent on the closed one, which the relay let go.
        assert_eq!(read_all(&mut first).await, b"");

        let exchange = [
            Step::Open("GET", "http://example.test/a", "HTTP/1.1"),
            Step::Out(req, headers(req, false)),
            Step::In(resp, headers(resp, true)),
            Step::Close(b"ok", 200),
        ];
        let mut steps: Vec<Step<'_>> = exchange.into();
        steps.extend([
            Step::Open("GET", "http://example.test/a", "HTTP/1.1"),
            Step::Out(req, headers(req, false)),
            Step::In(resp, headers(resp, true)),
            Step::Close(b"ok", 200),
        ]);
        assert_eq!(h.ledger().await, expected(&steps));
    });
}

#[test]
fn a_chunked_request_and_its_trailers_go_upstream_unchanged_and_are_recorded() {
    runtime().block_on(async {
        let mut h = harness().await;
        let (mut build, served) = h.connect(None);
        let head = b"POST http://example.test/up HTTP/1.1\r\nHost: example.test\r\nTransfer-Encoding: chunked\r\nExpect: 100-continue\r\n\r\n";
        let body = b"5\r\nhello\r\n6\r\n world\r\n0\r\nX-Sum: 1\r\n\r\n";
        build.write_all(head).await.unwrap();
        // The relay answers the expectation itself.
        let cont = b"HTTP/1.1 100 Continue\r\n\r\n";
        assert_eq!(read_n(&mut build, cont.len()).await, cont);
        build.write_all(body).await.unwrap();

        let (place, mut up) = h.upstreams.recv().await.unwrap();
        assert_eq!((place.host.as_str(), place.port), ("example.test", 80));
        let mut buf = Vec::new();
        let sent = upstream_head(&mut up, &mut buf).await;
        let mut want = b"POST /up HTTP/1.1".to_vec();
        want.extend_from_slice(&head[b"POST http://example.test/up HTTP/1.1".len()..]);
        assert_eq!(sent, want);
        while buf.len() < body.len() {
            let mut chunk = [0; 4096];
            let n = up.read(&mut chunk).await.unwrap();
            buf.extend_from_slice(&chunk[..n]);
        }
        assert_eq!(buf, body);

        // An interim response is not forwarded; an HTTP/1.0 response read to
        // the end gets the relay's Connection: close.
        up.write_all(b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.0 200 OK\r\nX-Up: 1\r\n\r\nbody")
            .await
            .unwrap();
        drop(up);
        let sent_head = b"HTTP/1.0 200 OK\r\nX-Up: 1\r\nConnection: close\r\n\r\n";
        let mut want = sent_head.to_vec();
        want.extend_from_slice(b"body");
        assert_eq!(read_all(&mut build).await, want);
        served.await.unwrap();

        let steps = [
            Step::Open("POST", "http://example.test/up", "HTTP/1.1"),
            Step::Out(head, headers(head, false)),
            Step::Out(b"hello world", Metadata::http_body(None)),
            Step::Out(b"X-Sum: 1\r\n\r\n", trailer(b"X-Sum: 1\r\n\r\n")),
            Step::In(sent_head, headers(sent_head, true)),
            Step::Close(b"body", 200),
        ];
        assert_eq!(h.ledger().await, expected(&steps));
    });
}

#[test]
fn response_trailers_are_forwarded_and_recorded_before_the_close() {
    runtime().block_on(async {
        let mut h = harness().await;
        let (mut build, served) = h.connect(Some("secure.test"));
        let req = b"GET /t HTTP/1.1\r\nHost: secure.test\r\nConnection: close\r\n\r\n";
        build.write_all(req).await.unwrap();
        let (place, mut up) = h.upstreams.recv().await.unwrap();
        assert_eq!(
            (place.host.as_str(), place.port, place.tls),
            ("secure.test", 443, true)
        );
        let mut buf = Vec::new();
        assert_eq!(upstream_head(&mut up, &mut buf).await, req);
        let resp = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
        let body = b"3\r\nabc\r\n0\r\nX-Done: yes\r\n\r\n";
        up.write_all(resp).await.unwrap();
        up.write_all(body).await.unwrap();
        // The build asked to close: the relay says so in what it sends.
        let sent = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
        let mut want = sent.to_vec();
        want.extend_from_slice(body);
        assert_eq!(read_all(&mut build).await, want);
        served.await.unwrap();

        let tr = b"X-Done: yes\r\n\r\n";
        let steps = [
            Step::Open("GET", "https://secure.test/t", "HTTP/1.1"),
            Step::Out(req, headers(req, false)),
            Step::In(sent, headers(sent, true)),
            Step::In(tr, trailer(tr)),
            Step::Close(b"abc", 200),
        ];
        assert_eq!(h.ledger().await, expected(&steps));
    });
}

/// A request, its method and URL as recorded, and the relay's reply.
type Case<'a> = (&'a [u8], &'a str, &'a str, u16, &'a [u8]);

#[test]
fn connect_upgrade_and_an_unreachable_upstream_get_recorded_replies() {
    runtime().block_on(async {
        let h = harness().await;
        let cases: [Case<'_>; 3] = [
            (
                b"CONNECT example.test:443 HTTP/1.1\r\nHost: example.test:443\r\n\r\n",
                "CONNECT",
                "example.test:443",
                400,
                b"not proxied: CONNECT and Upgrade\n",
            ),
            (
                b"GET /ws HTTP/1.1\r\nHost: example.test\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n",
                "GET",
                "http://example.test/ws",
                400,
                b"not proxied: CONNECT and Upgrade\n",
            ),
            (
                b"GET / HTTP/1.1\r\nHost: unreachable.test\r\n\r\n",
                "GET",
                "http://unreachable.test/",
                502,
                b"upstream unreachable\n",
            ),
        ];
        let mut steps = Vec::new();
        let mut blocks = Vec::new();
        for (req, method, url, status, body) in cases {
            let (mut build, served) = h.connect(None);
            build.write_all(req).await.unwrap();
            if status == 502 {
                // An unreachable upstream with no body leaves the
                // connection open.
                let reply = super::reply(status, "upstream unreachable", false);
                assert_eq!(read_n(&mut build, reply.len()).await, reply);
                drop(build);
            } else {
                let reply = super::reply(status, "not proxied: CONNECT and Upgrade", true);
                assert_eq!(read_all(&mut build).await, reply);
            }
            served.await.unwrap();
            let reply = super::reply(status, std::str::from_utf8(body).unwrap().trim_end(), status != 502);
            let split = reply.len() - body.len();
            blocks.push((req, method, url, status, body, reply[..split].to_vec()));
        }
        // The 502 is logged with its cause.
        let lines = h.log.lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].starts_with("Warn 502 for http://unreachable.test/: "),
            "{}",
            lines[0]
        );
        for (req, method, url, status, body, block) in &blocks {
            steps.push(Step::Open(method, url, "HTTP/1.1"));
            steps.push(Step::Out(req, headers(req, false)));
            steps.push(Step::In(block, headers(block, true)));
            steps.push(Step::Close(body, *status));
        }
        assert_eq!(h.ledger().await, expected(&steps));
    });
}

#[test]
fn after_completion_or_a_ledger_failure_requests_get_503_unrecorded() {
    runtime().block_on(async {
        let h = harness().await;
        let _ = h.gates.complete();
        let (mut build, served) = h.connect(None);
        build
            .write_all(b"GET / HTTP/1.1\r\nHost: example.test\r\n\r\n")
            .await
            .unwrap();
        assert_eq!(
            read_all(&mut build).await,
            super::reply(503, "build complete", true)
        );
        served.await.unwrap();
        assert_eq!(h.activity.0.load(Ordering::SeqCst), 0);
        assert_eq!(h.ledger().await, expected(&[]));

        let failed = Arc::new(FailClosed::default());
        failed.fail("reset".into());
        let gates = Gates::new(failed);
        assert_eq!(gates.refusal(), Some("ledger unavailable"));
        let _ = gates.complete();
        assert_eq!(gates.refusal(), Some("build complete"));
        assert_eq!(Gates::new(Arc::default()).refusal(), None);
    });
}

#[test]
fn a_ledger_reset_aborts_a_proxied_response_in_flight() {
    runtime().block_on(async {
        let (mut h, ledger) = harness_resettable().await;
        let (mut build, served) = h.connect(None);
        build
            .write_all(b"GET /big HTTP/1.1\r\nHost: example.test\r\n\r\n")
            .await
            .unwrap();
        let (_, mut up) = h.upstreams.recv().await.unwrap();
        upstream_head(&mut up, &mut Vec::new()).await;
        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 1000000\r\n\r\n";
        up.write_all(resp).await.unwrap();
        up.write_all(&[b'a'; 1000]).await.unwrap();
        assert_eq!(
            read_n(&mut build, resp.len() + 1000).await.len(),
            resp.len() + 1000
        );

        reset(&h, ledger).await;
        // Nothing more reaches the build, though the upstream would send it.
        let _ = up.write_all(&[b'a'; 1000]).await;
        assert_eq!(ended(&mut build).await, b"");
        served.await.unwrap();
        assert_eq!(read_all(&mut up).await, b"");
    });
}

#[test]
fn a_ledger_reset_aborts_an_input_and_an_artifact_in_flight() {
    runtime().block_on(async {
        let (mut h, ledger) = harness_resettable().await;
        // An input, streamed with its length known.
        let (mut input, input_served) = h.connect(None);
        input
            .write_all(b"GET /build-script HTTP/1.1\r\nHost: artifacts\r\n\r\n")
            .await
            .unwrap();
        let mut from = h.inputs.recv().await.unwrap();
        receive(&mut from).await;
        from.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000000\r\n\r\nabc")
            .await
            .unwrap();
        let head = super::head_bytes(200, "application/octet-stream", 1_000_000, false);
        assert_eq!(
            read_n(&mut input, head.len() + 3).await.len(),
            head.len() + 3
        );
        // An artifact, its body still coming.
        let (mut artifact, artifact_served) = h.connect(None);
        artifact
            .write_all(b"POST /a HTTP/1.1\r\nHost: artifacts\r\nContent-Length: 1000\r\n\r\nabc")
            .await
            .unwrap();
        let mut to = h.inputs.recv().await.unwrap();
        upstream_head(&mut to, &mut Vec::new()).await;

        reset(&h, ledger).await;
        let _ = from.write_all(b"def").await;
        let _ = artifact.write_all(b"def").await;
        assert_eq!(ended(&mut input).await, b"");
        assert_eq!(ended(&mut artifact).await, b"");
        input_served.await.unwrap();
        artifact_served.await.unwrap();
    });
}

/// The completion's wait (GUEST-61) covers each kind of exchange: a proxied
/// response, an input and an artifact in progress when the build completes
/// end whole and are recorded; what comes meanwhile is refused.
#[test]
fn what_is_in_progress_at_the_completion_ends_whole_while_it_waits() {
    runtime().block_on(async {
        let mut h = harness().await;
        let length = b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nabc";
        let (mut proxied, _a) = h.connect(None);
        let get = b"GET /a HTTP/1.1\r\nHost: example.test\r\n\r\n";
        proxied.write_all(get).await.unwrap();
        let mut up = answered(&mut h, false, Some(length)).await.unwrap();
        read_n(&mut proxied, length.len()).await;
        let (mut input, _b) = h.connect(None);
        input
            .write_all(b"GET /build-script HTTP/1.1\r\nHost: artifacts\r\n\r\n")
            .await
            .unwrap();
        let mut from = answered(&mut h, true, Some(length)).await.unwrap();
        let head = super::head_bytes(200, "application/octet-stream", 6, false);
        read_n(&mut input, head.len() + 3).await;
        let (mut artifact, _c) = h.connect(None);
        let post = b"POST /f HTTP/1.1\r\nHost: artifacts\r\nContent-Length: 6\r\n\r\n";
        artifact.write_all(post).await.unwrap();
        artifact.write_all(b"abc").await.unwrap();
        let mut to = h.inputs.recv().await.unwrap();
        upstream_head(&mut to, &mut Vec::new()).await;

        assert_eq!(h.gates.complete(), 3);
        let (mut late, _d) = h.connect(None);
        late.write_all(get).await.unwrap();
        assert_eq!(
            ended(&mut late).await,
            super::reply(503, "build complete", true)
        );

        let gates = Arc::clone(&h.gates);
        let drained = tokio::spawn(async move { gates.drained().await });
        up.write_all(b"def").await.unwrap();
        assert_eq!(read_n(&mut proxied, 3).await, b"def");
        from.write_all(b"def").await.unwrap();
        assert_eq!(read_n(&mut input, 3).await, b"def");
        assert!(!drained.is_finished(), "the artifact is still coming");
        artifact.write_all(b"def").await.unwrap();
        tokio::spawn(async move {
            let mut sink = [0; 4096];
            while !sink.windows(5).any(|w| w == b"0\r\n\r\n") {
                let _ = to.read(&mut sink).await.unwrap();
            }
            to.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            // Held open, as a collector's connection is.
            std::future::pending::<()>().await;
        });
        let stored = super::reply(200, "artifact stored: f (6 bytes)", false);
        assert_eq!(read_n(&mut artifact, stored.len()).await, stored);
        within("the drain", drained).await.unwrap();
        assert_eq!(h.gates.cut_off(), 0);

        // The three records that end them, among each other's, each state the
        // whole body.
        let ledger = h.ledger().await;
        let whole = hashed(b"abcdef").finish();
        let stated = ledger.windows(whole.len()).filter(|w| *w == whole);
        assert_eq!(stated.count(), 3);
    });
}

/// Without a wait, or at its end, what the ledger holds no close of is cut
/// off: its connection ends before the response does, though nothing more
/// comes from the other side, and the ledger holds its open and no close.
#[test]
fn what_is_in_progress_when_the_completion_cuts_it_off_ends_there() {
    runtime().block_on(async {
        let mut h = harness().await;
        let (mut build, served) = h.connect(None);
        let req = b"GET /a HTTP/1.1\r\nHost: example.test\r\n\r\n";
        let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nabc";
        build.write_all(req).await.unwrap();
        let mut up = answered(&mut h, false, Some(answer)).await.unwrap();
        read_n(&mut build, answer.len()).await;
        assert_eq!(h.gates.complete(), 1);
        assert_eq!(h.gates.cut_off(), 1);
        assert_eq!(ended(&mut build).await, b"");
        served.await.unwrap();
        assert_eq!(read_all(&mut up).await, b"");
        let head = &answer[..answer.len() - 3];
        let steps = [
            Step::Open("GET", "http://example.test/a", "HTTP/1.1"),
            Step::Out(req, headers(req, false)),
            Step::In(head, headers(head, true)),
        ];
        assert_eq!(h.ledger().await, expected(&steps));
    });
}

/// What the other side of the relay (the upstream, or the collector for an
/// input) answers a request with; `None` for a reply of the relay's own.
async fn answered(h: &mut Harness, input: bool, answer: Option<&[u8]>) -> Option<DuplexStream> {
    let answer = answer?;
    let mut from = if input {
        h.inputs.recv().await.unwrap()
    } else {
        h.upstreams.recv().await.unwrap().1
    };
    receive(&mut from).await;
    from.write_all(answer).await.unwrap();
    Some(from)
}

/// The build has all of a recorded response but its last byte, for which
/// its connection has no room, and the ledger ends: it must hold the
/// exchange's close, since the build that then reads the last byte has the
/// whole response, and could have completed.
fn closed_before_its_last_byte(
    request: &[u8],
    answer: Option<&[u8]>,
    response: &[u8],
    steps: &[Step<'_>],
) {
    runtime().block_on(async {
        let what = String::from_utf8_lossy(request).into_owned();
        let mut h = harness().await;
        let (mut build, served) = h.connect_holding(None, response.len() - 1);
        build.write_all(request).await.unwrap();
        let input = what.contains("Host: artifacts");
        let from = answered(&mut h, input, answer).await;
        // Paused time moves only once nothing else can run: the relay has done
        // all it can without the build reading.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let ledger = within("the ledger", h.ledger()).await;
        assert_eq!(ledger, expected(steps), "the ledger of {what}");
        let got = within("the response", read_n(&mut build, response.len())).await;
        assert_eq!(got, response, "the response to {what}");
        drop((build, from));
        served.await.unwrap();
    });
}

#[test]
fn the_relays_own_reply_is_closed_in_the_ledger_before_its_last_byte() {
    for (method, url, status, line, close) in [
        (
            "GET",
            "http://unreachable.test/x",
            502,
            "upstream unreachable",
            false,
        ),
        // A reply with no body: its head's end is its last byte.
        (
            "HEAD",
            "http://unreachable.test/x",
            502,
            "upstream unreachable",
            false,
        ),
        (
            "CONNECT",
            "example.test:443",
            400,
            "not proxied: CONNECT and Upgrade",
            true,
        ),
    ] {
        let req = format!("{method} {url} HTTP/1.1\r\nHost: unreachable.test\r\n\r\n");
        let req = req.as_bytes();
        let response = super::answering(method, super::reply(status, line, close));
        let head = super::answering("HEAD", response.clone());
        let steps = [
            Step::Open(method, url, "HTTP/1.1"),
            Step::Out(req, headers(req, false)),
            Step::In(&head, headers(&head, true)),
            Step::Close(&response[head.len()..], status),
        ];
        closed_before_its_last_byte(req, None, &response, &steps);
    }
}

#[test]
fn a_proxied_response_is_closed_in_the_ledger_before_its_last_byte() {
    let length: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n";
    let chunked: &[u8] = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
    let empty: &[u8] = b"HTTP/1.1 204 No Content\r\n\r\n";
    let trailers: &[u8] = b"X-Done: yes\r\n\r\n";
    // The method, the head, the body as sent, its bytes and trailers
    // as recorded, and the status.
    for (method, head, body, data, trailers, status) in [
        ("GET", length, &b"hello"[..], &b"hello"[..], None, 200),
        (
            "GET",
            chunked,
            b"5\r\nhello\r\n0\r\n\r\n",
            b"hello",
            None,
            200,
        ),
        (
            "GET",
            chunked,
            b"5\r\nhello\r\n0\r\nX-Done: yes\r\n\r\n",
            b"hello",
            Some(trailers),
            200,
        ),
        ("GET", empty, b"", b"", None, 204),
        ("HEAD", length, b"", b"", None, 200),
    ] {
        let req = format!("{method} /a HTTP/1.1\r\nHost: example.test\r\n\r\n");
        let req = req.as_bytes();
        let response = [head, body].concat();
        let mut steps = vec![
            Step::Open(method, "http://example.test/a", "HTTP/1.1"),
            Step::Out(req, headers(req, false)),
            Step::In(head, headers(head, true)),
        ];
        steps.extend(trailers.map(|t| Step::In(t, trailer(t))));
        steps.push(Step::Close(data, status));
        closed_before_its_last_byte(req, Some(&response), &response, &steps);
    }
}

/// The end of a chunked response, from its last chunk on, reaches the relay
/// in several reads: the build gets none of it before the ledger has the
/// close, since a client may take the last chunk alone for the whole
/// response (busybox's wget does).
#[test]
fn a_chunked_end_in_several_reads_is_closed_in_the_ledger_before_any_of_it() {
    let head: &[u8] = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
    let start = [head, b"5\r\nhello\r\n"].concat();
    let trailers: &[u8] = b"X-Done: yes\r\n\r\n";
    let req = b"GET /a HTTP/1.1\r\nHost: example.test\r\n\r\n";
    // The end's reads, and its trailers as recorded.
    let cases: [(&[&str], Option<&[u8]>); 5] = [
        (&["0\r\n", "\r\n"], None),
        (&["0\r\n", "X-Done: yes\r\n", "\r\n"], Some(trailers)),
        (&["0;last=1\r\n", "\r\n"], None),
        (&["0", "\r", "\n", "\r", "\n"], None),
        (&["0\r\nX-Do", "ne: yes\r\n\r", "\n"], Some(trailers)),
    ];
    runtime().block_on(async {
        for (reads, trailers) in cases {
            let mut h = harness().await;
            // Room for the start alone: whatever the relay sends of the end
            // before its close is recorded stops it there.
            let (mut build, served) = h.connect_holding(None, start.len());
            build.write_all(req).await.unwrap();
            let mut from = answered(&mut h, false, Some(&start)).await.unwrap();
            for read in reads {
                // The relay takes what came before: each is a read of its own.
                tokio::time::sleep(Duration::from_secs(1)).await;
                from.write_all(read.as_bytes()).await.unwrap();
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            let mut steps = vec![
                Step::Open("GET", "http://example.test/a", "HTTP/1.1"),
                Step::Out(req, headers(req, false)),
                Step::In(head, headers(head, true)),
            ];
            steps.extend(trailers.map(|t| Step::In(t, trailer(t))));
            steps.push(Step::Close(b"hello", 200));
            let ledger = within("the ledger", h.ledger()).await;
            assert_eq!(ledger, expected(&steps), "the ledger of {reads:?}");
            let whole = [&start[..], reads.concat().as_bytes()].concat();
            let got = within("the response", read_n(&mut build, whole.len())).await;
            assert_eq!(got, whole, "the response ended by {reads:?}");
            drop((build, from));
            served.await.unwrap();
        }
    });
}

#[test]
fn an_input_is_closed_in_the_ledger_before_its_last_byte() {
    for (answer, body) in [
        (
            &b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\necho"[..],
            &b"echo"[..],
        ),
        (b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n", b""),
        (
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\necho\r\n0\r\n\r\n",
            b"echo",
        ),
    ] {
        let req = b"GET /build-script HTTP/1.1\r\nHost: artifacts\r\n\r\n";
        let response = super::reply_bytes(200, "application/octet-stream", body, false);
        let steps = [
            Step::Open("GET", "http://artifacts/build-script", "HTTP/1.1"),
            Step::Close(body, 200),
        ];
        closed_before_its_last_byte(req, Some(answer), &response, &steps);
    }
}

/// The end of a response framed by the connection's close is that close:
/// the build that sees it has a ledger with the exchange's.
#[test]
fn a_response_until_close_is_closed_in_the_ledger_before_its_connection() {
    runtime().block_on(async {
        let mut h = harness().await;
        let (mut build, _served) = h.connect(None);
        let req = b"GET /a HTTP/1.1\r\nHost: example.test\r\nConnection: close\r\n\r\n";
        let head = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n";
        build.write_all(req).await.unwrap();
        let answer = [&head[..], b"hello"].concat();
        drop(answered(&mut h, false, Some(&answer)).await);
        assert_eq!(ended(&mut build).await, answer);
        let steps = [
            Step::Open("GET", "http://example.test/a", "HTTP/1.1"),
            Step::Out(req, headers(req, false)),
            Step::In(head, headers(head, true)),
            Step::Close(b"hello", 200),
        ];
        assert_eq!(h.ledger().await, expected(&steps));
    });
}

/// The ledger ends while a response is on its way: its close can no longer
/// be recorded, so the build gets what came before, and not the end.
#[test]
fn a_response_whose_close_cannot_be_recorded_never_reaches_its_end() {
    let proxied = "GET /a HTTP/1.1\r\nHost: example.test\r\n\r\n";
    let input = "GET /build-script HTTP/1.1\r\nHost: artifacts\r\n\r\n";
    let length = b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nabc";
    let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n";
    // The last chunk has come, what follows it has not: it is held, for a
    // client may stop there.
    let last_chunk = [&chunked[..], b"0\r\n"].concat();
    let trailer_begun = [&chunked[..], b"0\r\nX-Done: yes\r\n"].concat();
    let served_head = super::head_bytes(200, "application/octet-stream", 6, false);
    let served_input = [&served_head[..], b"abc"].concat();
    runtime().block_on(async {
        for (request, answer, before, end) in [
            (proxied, &length[..], &length[..], &b"def"[..]),
            (proxied, chunked, chunked, b"0\r\n\r\n"),
            (proxied, &last_chunk, chunked, b"\r\n"),
            (proxied, &trailer_begun, chunked, b"\r\n"),
            (input, length, &served_input, b"def"),
        ] {
            let mut h = harness().await;
            let (mut build, served) = h.connect(None);
            build.write_all(request.as_bytes()).await.unwrap();
            let from = answered(&mut h, request == input, Some(answer)).await;
            let got = within("the start", read_n(&mut build, before.len())).await;
            assert_eq!(got, before);

            h.ledger().await;
            from.unwrap().write_all(end).await.unwrap();
            assert_eq!(ended(&mut build).await, b"", "after the end of {request}");
            served.await.unwrap();
        }
    });
}

#[test]
fn after_a_ledger_reset_recordable_requests_get_503_and_the_rest_still_answers() {
    runtime().block_on(async {
        let (mut h, ledger) = harness_resettable().await;
        reset(&h, ledger).await;
        let unavailable = super::reply(503, "ledger unavailable", true);
        for (req, want) in [
            (
                "GET / HTTP/1.1\r\nHost: example.test\r\n\r\n",
                unavailable.clone(),
            ),
            (
                "GET /build-script HTTP/1.1\r\nHost: artifacts\r\n\r\n",
                unavailable.clone(),
            ),
            ("GET /f HTTP/1.1\r\nHost: cwd\r\n\r\n", unavailable.clone()),
            (
                "POST /f HTTP/1.1\r\nHost: artifacts\r\nContent-Length: 1\r\n\r\nx",
                unavailable.clone(),
            ),
            (
                "GET /heartbeat HTTP/1.1\r\nHost: artifacts\r\nConnection: close\r\n\r\n",
                super::reply(200, "ok", true),
            ),
            (
                "POST /exit?code=0 HTTP/1.1\r\nHost: artifacts\r\nConnection: close\r\n\r\n",
                super::reply(200, "ok", true),
            ),
        ] {
            let (mut build, served) = h.connect(None);
            build.write_all(req.as_bytes()).await.unwrap();
            assert_eq!(read_all(&mut build).await, want, "{req}");
            served.await.unwrap();
        }
        // Nothing was dialled or fetched.
        assert!(h.upstreams.try_recv().is_err());
        assert!(h.inputs.try_recv().is_err());
        assert_eq!(*h.done.0.lock().unwrap(), [(0, None)]);
    });
}

#[test]
fn a_request_for_cwd_that_is_not_a_get_gets_404_and_is_never_proxied() {
    runtime().block_on(async {
        let mut h = harness().await;
        let (mut build, served) = h.connect(None);
        let not_found = super::reply(404, "not found", false);
        // A HEAD's 404 is its head alone, the length kept (RFC 9112,
        // section 6.3): the next reply on the connection follows it at once.
        let head_only = super::head_bytes(404, super::TEXT, 10, false);
        for (req, want) in [
            (
                "POST /x HTTP/1.1\r\nHost: cwd\r\nContent-Length: 2\r\n\r\nhi",
                &not_found,
            ),
            (
                "PUT http://cwd/x HTTP/1.1\r\nHost: example.test\r\nContent-Length: 0\r\n\r\n",
                &not_found,
            ),
            ("HEAD /x HTTP/1.1\r\nHost: CWD.\r\n\r\n", &head_only),
            (
                "HEAD http://cwd/x HTTP/1.1\r\nHost: cwd\r\n\r\n",
                &head_only,
            ),
            ("DELETE / HTTP/1.1\r\nHost: cwd:80\r\n\r\n", &not_found),
        ] {
            build.write_all(req.as_bytes()).await.unwrap();
            let got = within("the 404", read_n(&mut build, want.len())).await;
            assert_eq!(&got, want, "{req}");
        }
        drop(build);
        served.await.unwrap();
        assert!(h.upstreams.try_recv().is_err(), "a cwd request was proxied");
        assert!(h.inputs.try_recv().is_err());
        assert_eq!(h.activity.0.load(Ordering::SeqCst), 0);
        assert_eq!(h.ledger().await, expected(&[]));
    });
}

#[test]
fn a_head_over_the_limit_gets_431_and_the_reserved_hosts_are_not_proxied() {
    runtime().block_on(async {
        let mut h = harness().await;
        let (mut build, served) = h.connect(None);
        let mut big = b"GET / HTTP/1.1\r\nHost: example.test\r\nX-Big: ".to_vec();
        big.resize(http::MAX_HEAD + 10, b'a');
        // The relay stops reading at the limit.
        let _ = build.write_all(&big).await;
        assert_eq!(
            read_all(&mut build).await,
            super::reply(431, "request header too large", true)
        );
        served.await.unwrap();

        for host in ["artifacts", "ARTIFACTS.", "artifacts:80"] {
            let (mut build, served) = h.connect(None);
            let req = format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
            build.write_all(req.as_bytes()).await.unwrap();
            let got = read_all(&mut build).await;
            assert_eq!(got, super::reply(404, "not found", true), "{host}");
            served.await.unwrap();
        }
        assert!(h.upstreams.try_recv().is_err());
        assert_eq!(h.ledger().await, expected(&[]));
    });
}

#[test]
fn a_request_is_routed_by_its_absolute_url_its_host_or_the_server_name() {
    let request = |head: &str| http::read_request(head.as_bytes()).unwrap().unwrap().0;
    let place = |t: &Target| {
        (
            t.tls,
            t.host.clone(),
            t.routed.clone(),
            t.port,
            t.path.clone(),
            t.url.clone(),
        )
    };
    let cases = [
        (
            "GET HTTPS://example.test:8443 HTTP/1.1\r\nHost: x\r\n\r\n",
            None,
            (
                true,
                "example.test",
                "example.test",
                8443,
                "/",
                "HTTPS://example.test:8443",
            ),
        ),
        (
            "GET http://[::1]/p HTTP/1.1\r\n\r\n",
            None,
            (false, "[::1]", "[::1]", 80, "/p", "http://[::1]/p"),
        ),
        (
            "GET /p HTTP/1.0\r\nHost: example.test:81\r\n\r\n",
            None,
            (
                false,
                "example.test",
                "example.test",
                81,
                "/p",
                "http://example.test:81/p",
            ),
        ),
        (
            "GET /p HTTP/1.1\r\nHost: other.test\r\n\r\n",
            Some("sni.test"),
            // Inside TLS the Host decides a reserved host, and the request
            // goes to the server name (GUEST-17, GUEST-43).
            (
                true,
                "sni.test",
                "other.test",
                443,
                "/p",
                "https://sni.test/p",
            ),
        ),
        (
            "GET /p HTTP/1.1\r\n\r\n",
            Some("sni.test"),
            (
                true,
                "sni.test",
                "sni.test",
                443,
                "/p",
                "https://sni.test/p",
            ),
        ),
    ];
    for (head, sni, (tls, host, routed, port, path, url)) in cases {
        let t = target(&request(head), sni).unwrap();
        assert_eq!(
            place(&t),
            (
                tls,
                host.into(),
                routed.into(),
                port,
                path.into(),
                url.into()
            ),
            "{head}"
        );
    }
    for head in [
        "GET /p HTTP/1.1\r\n\r\n",
        "GET /p HTTP/1.1\r\nHost: example.test:0\r\n\r\n",
        "GET * HTTP/1.1\r\nHost: example.test\r\n\r\n",
        "GET http:///p HTTP/1.1\r\n\r\n",
    ] {
        assert!(target(&request(head), None).is_err(), "{head}");
    }
}

#[test]
fn a_status_outside_100_to_599_is_a_recorded_502() {
    runtime().block_on(async {
        let mut h = harness().await;
        let (mut build, served) = h.connect(None);
        let req = b"GET / HTTP/1.1\r\nHost: example.test\r\n\r\n";
        build.write_all(req).await.unwrap();
        let (_, mut up) = h.upstreams.recv().await.unwrap();
        upstream_head(&mut up, &mut Vec::new()).await;
        up.write_all(b"HTTP/1.1 600 Odd\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        let reply = super::reply(502, "upstream unreachable", false);
        assert_eq!(read_n(&mut build, reply.len()).await, reply);
        drop(build);
        served.await.unwrap();

        assert_eq!(
            h.log.lines(),
            ["Warn 502 for http://example.test/: the upstream's status 600 is out of range"]
        );
        let body = b"upstream unreachable\n";
        let block = &reply[..reply.len() - body.len()];
        let steps = [
            Step::Open("GET", "http://example.test/", "HTTP/1.1"),
            Step::Out(req, headers(req, false)),
            Step::In(block, headers(block, true)),
            Step::Close(body, 502),
        ];
        assert_eq!(h.ledger().await, expected(&steps));
    });
}

/// A request at the collector's end: its head and its body, decoded.
async fn receive(s: &mut DuplexStream) -> (http::Request, Vec<u8>) {
    let mut buf = Vec::new();
    let head = upstream_head(s, &mut buf).await;
    let (request, _) = http::read_request(&head).unwrap().unwrap();
    let mut body = Vec::new();
    let mut chunk = [0; 4096];
    match http::request_framing(&request).unwrap() {
        http::Framing::Length(n) => {
            while (buf.len() as u64) < n {
                let got = s.read(&mut chunk).await.unwrap();
                assert!(got > 0);
                buf.extend_from_slice(&chunk[..got]);
            }
            body = buf;
        }
        http::Framing::Chunked => {
            let mut decoder = Chunked::new();
            loop {
                let progress = decoder.decode(&buf, &mut body).unwrap();
                buf.drain(..progress.consumed);
                if progress.end.is_some() {
                    break;
                }
                let got = s.read(&mut chunk).await.unwrap();
                assert!(got > 0);
                buf.extend_from_slice(&chunk[..got]);
            }
        }
        _ => {}
    }
    (request, body)
}

/// Serves one input at the collector's end: the path asked for.
async fn serve_input(h: &mut Harness, reply: &[u8]) -> String {
    let mut s = h.inputs.recv().await.unwrap();
    let (request, _) = receive(&mut s).await;
    s.write_all(reply).await.unwrap();
    request.target
}

#[test]
fn a_head_to_an_unreachable_upstream_gets_the_502_head_alone_recorded() {
    runtime().block_on(async {
        let h = harness().await;
        let (mut build, served) = h.connect(None);
        let req = b"HEAD /x HTTP/1.1\r\nHost: unreachable.test\r\n\r\n";
        build.write_all(req).await.unwrap();
        // The head alone, the length kept, and the connection open: the
        // next reply follows it at once.
        let head = super::head_bytes(502, super::TEXT, 21, false);
        assert_eq!(
            within("the 502", read_n(&mut build, head.len())).await,
            head
        );
        build
            .write_all(b"GET /heartbeat HTTP/1.1\r\nHost: artifacts\r\n\r\n")
            .await
            .unwrap();
        let ok = super::reply(200, "ok", false);
        assert_eq!(within("the 200", read_n(&mut build, ok.len())).await, ok);
        drop(build);
        served.await.unwrap();
        let steps = [
            Step::Open("HEAD", "http://unreachable.test/x", "HTTP/1.1"),
            Step::Out(req, headers(req, false)),
            Step::In(&head, headers(&head, true)),
            Step::Close(b"", 502),
        ];
        assert_eq!(h.ledger().await, expected(&steps));
    });
}

#[test]
fn the_fixed_paths_answer_their_method_on_a_kept_connection_unrecorded() {
    runtime().block_on(async {
        let mut h = harness().await;
        let (mut build, served) = h.connect(None);
        let ok = super::reply(200, "ok", false);
        let not_found = super::reply(404, "not found", false);
        // A HEAD gets the head alone (RFC 9112, section 6.3).
        let head_only = super::head_bytes(404, super::TEXT, 10, false);
        let cases: [(&str, Vec<u8>); 17] = [
            ("GET /heartbeat", ok.clone()),
            ("GET /%68eartbeat?x=1", ok.clone()),
            ("POST /heartbeat", not_found.clone()),
            ("HEAD /heartbeat", head_only.clone()),
            ("HEAD /build-script", head_only.clone()),
            ("HEAD /nothing", head_only.clone()),
            ("GET /exit?code=7", not_found.clone()),
            ("POST /exit?code=7", ok.clone()),
            ("POST /exit?code=7x", ok.clone()),
            (
                "GET /ca.pem",
                super::reply_bytes(200, "application/x-pem-file", b"-----PEM-----\n", false),
            ),
            (
                "GET /ca.crl",
                super::reply_bytes(200, "application/pkix-crl", &[0x30, 0x00], false),
            ),
            ("GET /nothing", not_found.clone()),
            // The truststores answer a GET alone (GUEST-58); a POST to one
            // is an upload, which a_post_to_a_truststore_path_is_an_upload
            // holds. A /ca.<format> no requirement gives is not served.
            (
                "GET /ca.jks",
                super::reply_bytes(200, "application/x-java-keystore", b"jks-bytes", false),
            ),
            (
                "GET /ca.p12",
                super::reply_bytes(200, "application/x-pkcs12", b"p12-bytes", false),
            ),
            ("PUT /ca.jks", not_found.clone()),
            ("HEAD /ca.p12", head_only.clone()),
            ("GET /ca.der", not_found.clone()),
        ];
        for (line, want) in cases {
            let req = format!("{line} HTTP/1.1\r\nHost: artifacts\r\nContent-Length: 2\r\n\r\nhi");
            build.write_all(req.as_bytes()).await.unwrap();
            assert_eq!(read_n(&mut build, want.len()).await, want, "{line}");
        }
        drop(build);
        served.await.unwrap();
        assert_eq!(h.activity.0.load(Ordering::SeqCst), 2);
        assert_eq!(
            *h.done.0.lock().unwrap(),
            [
                (7, None),
                (1, Some("exit code \"7x\" could not be read".to_owned()))
            ]
        );
        assert!(h.upstreams.try_recv().is_err());
        assert_eq!(h.ledger().await, expected(&[]));
    });
}

#[test]
fn inputs_are_served_from_the_collector_and_recorded() {
    runtime().block_on(async {
        let mut h = harness().await;
        let (mut build, served) = h.connect(None);
        let get = |path: &str, host: &str| format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n");

        // The build script, its length known.
        build
            .write_all(get("/build-script", "artifacts").as_bytes())
            .await
            .unwrap();
        let asked = serve_input(&mut h, b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\necho").await;
        assert_eq!(asked, "/v1/build-script");
        let want = super::reply_bytes(200, "application/octet-stream", b"echo", false);
        assert_eq!(read_n(&mut build, want.len()).await, want);

        // No bootstrap config.
        build
            .write_all(get("/bootstrap", "artifacts").as_bytes())
            .await
            .unwrap();
        serve_input(
            &mut h,
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n",
        )
        .await;
        let want = super::reply(404, "no bootstrap config", false);
        assert_eq!(read_n(&mut build, want.len()).await, want);

        // A listing of cwd is not recorded; a file, chunked, is.
        build.write_all(get("//", "cwd").as_bytes()).await.unwrap();
        let asked = serve_input(
            &mut h,
            b"HTTP/1.1 200 OK\r\nWarden-Context: list\r\nContent-Length: 2\r\n\r\na\n",
        )
        .await;
        assert_eq!(asked, "/v1/context/");
        let want = super::reply_bytes(200, "text/plain", b"a\n", false);
        assert_eq!(read_n(&mut build, want.len()).await, want);
        build.write_all(get("/a", "CWD").as_bytes()).await.unwrap();
        let asked = serve_input(
            &mut h,
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n",
        )
        .await;
        assert_eq!(asked, "/v1/context/a");
        let want = super::reply_bytes(200, "application/octet-stream", b"abc", false);
        assert_eq!(read_n(&mut build, want.len()).await, want);

        // A path that breaks the rule is refused; a missing one is a 404.
        build
            .write_all(get("/%2e%2e/x", "cwd").as_bytes())
            .await
            .unwrap();
        let want = super::reply(403, "forbidden", false);
        assert_eq!(read_n(&mut build, want.len()).await, want);
        build
            .write_all(get("/gone", "cwd").as_bytes())
            .await
            .unwrap();
        serve_input(
            &mut h,
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n",
        )
        .await;
        let want = super::reply(404, "not found: gone", false);
        assert_eq!(read_n(&mut build, want.len()).await, want);
        drop(build);
        served.await.unwrap();

        let steps = [
            Step::Open("GET", "http://artifacts/build-script", "HTTP/1.1"),
            Step::Close(b"echo", 200),
            Step::Open("GET", "http://CWD/a", "HTTP/1.1"),
            Step::Close(b"abc", 200),
        ];
        assert_eq!(h.ledger().await, expected(&steps));
    });
}

#[test]
fn an_artifact_is_streamed_to_the_collector_and_recorded() {
    runtime().block_on(async {
        let mut h = harness().await;
        let (mut build, served) = h.connect(None);
        let named = b"POST /a%2Fb?x=1 HTTP/1.1\r\nHost: artifacts\r\nContent-Length: 5\r\n\r\n";
        build.write_all(named).await.unwrap();
        build.write_all(b"hello").await.unwrap();
        let mut s = h.inputs.recv().await.unwrap();
        let (request, body) = receive(&mut s).await;
        assert!(
            request
                .block
                .as_bytes()
                .starts_with(b"PUT /v1/artifacts/a/b HTTP/1.1\r\n")
        );
        assert_eq!(body, b"hello");
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        let want = super::reply(200, "artifact stored: a/b (5 bytes)", false);
        assert_eq!(read_n(&mut build, want.len()).await, want);

        let unnamed = b"POST / HTTP/1.1\r\nHost: artifacts\r\nTransfer-Encoding: chunked\r\n\r\n";
        build.write_all(unnamed).await.unwrap();
        build.write_all(b"2\r\nhi\r\n0\r\n\r\n").await.unwrap();
        let mut s = h.inputs.recv().await.unwrap();
        let (request, body) = receive(&mut s).await;
        assert!(
            request
                .block
                .as_bytes()
                .starts_with(b"PUT /v1/artifacts/unnamed ")
        );
        assert_eq!(body, b"hi");
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        let want = super::reply(200, "artifact stored: unnamed (2 bytes)", false);
        assert_eq!(read_n(&mut build, want.len()).await, want);

        // An invalid name stores and records nothing.
        build
            .write_all(b"POST /.x HTTP/1.1\r\nHost: artifacts\r\nContent-Length: 1\r\n\r\nx")
            .await
            .unwrap();
        let want = super::reply(400, "invalid artifact name", true);
        assert_eq!(read_all(&mut build).await, want);
        served.await.unwrap();

        let steps = [
            Step::Open("POST", "http://artifacts/a%2Fb?x=1", "HTTP/1.1"),
            Step::Out(named, headers(named, false)),
            Step::Artifact(b"hello", "a/b"),
            Step::Open("POST", "http://artifacts/", "HTTP/1.1"),
            Step::Out(unnamed, headers(unnamed, false)),
            Step::Artifact(b"hi", "unnamed"),
        ];
        assert_eq!(h.ledger().await, expected(&steps));
    });
}

#[test]
fn a_post_to_a_truststore_path_is_an_upload() {
    runtime().block_on(async {
        let mut h = harness().await;
        let (mut build, served) = h.connect(None);
        let post = b"POST /ca.jks HTTP/1.1\r\nHost: artifacts\r\nContent-Length: 3\r\n\r\n";
        build.write_all(post).await.unwrap();
        build.write_all(b"own").await.unwrap();
        let mut s = h.inputs.recv().await.unwrap();
        let (request, body) = receive(&mut s).await;
        assert!(
            request
                .block
                .as_bytes()
                .starts_with(b"PUT /v1/artifacts/ca.jks ")
        );
        assert_eq!(body, b"own");
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        let want = super::reply(200, "artifact stored: ca.jks (3 bytes)", false);
        assert_eq!(read_n(&mut build, want.len()).await, want);
        // The GET still answers the truststore, not the artifact.
        build
            .write_all(b"GET /ca.jks HTTP/1.1\r\nHost: artifacts\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let want = super::reply_bytes(200, "application/x-java-keystore", b"jks-bytes", true);
        assert_eq!(read_all(&mut build).await, want);
        served.await.unwrap();
        let steps = [
            Step::Open("POST", "http://artifacts/ca.jks", "HTTP/1.1"),
            Step::Out(post, headers(post, false)),
            Step::Artifact(b"own", "ca.jks"),
        ];
        assert_eq!(h.ledger().await, expected(&steps));
    });
}

#[test]
fn a_refused_artifact_closes_its_exchange_with_its_status() {
    assert_eq!(MAX_ARTIFACT, 2_147_483_648);
    runtime().block_on(async {
        let mut h = harness_with(4).await;
        // Over the limit by its length, and streamed past it.
        let by_length = b"POST /big HTTP/1.1\r\nHost: artifacts\r\nContent-Length: 5\r\n\r\n";
        let streamed =
            b"POST /big HTTP/1.1\r\nHost: artifacts\r\nTransfer-Encoding: chunked\r\n\r\n";
        let stored = b"POST /x HTTP/1.1\r\nHost: artifacts\r\nContent-Length: 1\r\n\r\n";
        let too_large = super::reply(413, "artifact size limit exceeded", true);

        let (mut build, served) = h.connect(None);
        build.write_all(by_length).await.unwrap();
        assert_eq!(read_all(&mut build).await, too_large);
        served.await.unwrap();

        let (mut build, served) = h.connect(None);
        build.write_all(streamed).await.unwrap();
        build.write_all(b"3\r\nabc\r\n3\r\ndef\r\n").await.unwrap();
        let _upload = h.inputs.recv().await.unwrap();
        assert_eq!(read_all(&mut build).await, too_large);
        served.await.unwrap();

        // The collector does not store it.
        let (mut build, served) = h.connect(None);
        build.write_all(stored).await.unwrap();
        build.write_all(b"x").await.unwrap();
        let mut s = h.inputs.recv().await.unwrap();
        receive(&mut s).await;
        s.write_all(b"HTTP/1.1 507 Insufficient Storage\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        let want = super::reply_bytes(500, super::TEXT, b"storage error", true);
        assert_eq!(read_all(&mut build).await, want);
        served.await.unwrap();

        let steps = [
            Step::Open("POST", "http://artifacts/big", "HTTP/1.1"),
            Step::Out(by_length, headers(by_length, false)),
            Step::Refused(413),
            Step::Open("POST", "http://artifacts/big", "HTTP/1.1"),
            Step::Out(streamed, headers(streamed, false)),
            Step::Refused(413),
            Step::Open("POST", "http://artifacts/x", "HTTP/1.1"),
            Step::Out(stored, headers(stored, false)),
            Step::Refused(500),
        ];
        assert_eq!(h.ledger().await, expected(&steps));
    });
}

#[test]
fn after_completion_inputs_and_artifacts_get_503_and_the_heartbeat_still_answers() {
    runtime().block_on(async {
        let h = harness().await;
        let _ = h.gates.complete();
        for (req, want) in [
            (
                "GET /build-script HTTP/1.1\r\nHost: artifacts\r\n\r\n",
                super::reply(503, "build complete", true),
            ),
            (
                "GET /f HTTP/1.1\r\nHost: cwd\r\n\r\n",
                super::reply(503, "build complete", true),
            ),
            (
                "POST /f HTTP/1.1\r\nHost: artifacts\r\nContent-Length: 1\r\n\r\nx",
                super::reply(503, "build complete", true),
            ),
            (
                "GET /heartbeat HTTP/1.1\r\nHost: artifacts\r\nConnection: close\r\n\r\n",
                super::reply(200, "ok", true),
            ),
        ] {
            let (mut build, served) = h.connect(None);
            build.write_all(req.as_bytes()).await.unwrap();
            assert_eq!(read_all(&mut build).await, want, "{req}");
            served.await.unwrap();
        }
        assert_eq!(h.ledger().await, expected(&[]));
    });
}

#[test]
fn an_intercepted_connection_is_proxied_over_tls_and_recorded_under_its_server_name() {
    use crate::clock::{Clock, SystemClock};
    use crate::tls::{self, Authority, Interceptor};
    use rustls::pki_types::ServerName;

    runtime().block_on(async {
        let mut h = harness().await;
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let authority = Arc::new(Authority::new(clock.now(), None).unwrap());
        let roots = vec![authority.der().to_vec()];
        let interceptor = Interceptor::new(authority, clock, Box::new(|_| {}));
        let (near, far) = tokio::io::duplex(1 << 16);
        let proxy = Arc::clone(&h.proxy);
        let config = interceptor.server_config().unwrap();
        let served = tokio::spawn(async move {
            proxy.serve_intercepted(Box::new(far), config).await;
        });
        let client = tokio_rustls::TlsConnector::from(tls::upstream(&roots).unwrap());
        let name = ServerName::try_from("secure.test").unwrap();
        let mut build = client.connect(name, near).await.unwrap();
        let req = b"GET /x HTTP/1.1\r\nHost: secure.test\r\nConnection: close\r\n\r\n";
        build.write_all(req).await.unwrap();
        build.flush().await.unwrap();

        let (place, mut up) = h.upstreams.recv().await.unwrap();
        assert_eq!(
            (place.host.as_str(), place.port, place.tls),
            ("secure.test", 443, true)
        );
        upstream_head(&mut up, &mut Vec::new()).await;
        let resp = b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n";
        up.write_all(resp).await.unwrap();
        let mut got = Vec::new();
        let _ = build.read_to_end(&mut got).await;
        assert_eq!(got, resp);
        served.await.unwrap();

        let steps = [
            Step::Open("GET", "https://secure.test/x", "HTTP/1.1"),
            Step::Out(req, headers(req, false)),
            Step::In(resp, headers(resp, true)),
            Step::Close(b"", 204),
        ];
        assert_eq!(h.ledger().await, expected(&steps));
    });
}

#[test]
fn with_capture_all_each_head_and_body_is_captured_with_its_hash() {
    runtime().block_on(async {
        let mut h = harness_capturing(MAX_ARTIFACT, Capture::All).await;
        let (mut build, served) = h.connect(None);
        let req = b"POST /up/x?q=1 HTTP/1.1\r\nHost: example.test:8080\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc";
        build.write_all(req).await.unwrap();
        let (_, mut up) = h.upstreams.recv().await.unwrap();
        let mut buf = Vec::new();
        upstream_head(&mut up, &mut buf).await;
        while buf.len() < 3 {
            let mut chunk = [0; 64];
            let n = up.read(&mut chunk).await.unwrap();
            buf.extend_from_slice(&chunk[..n]);
        }
        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
        up.write_all(resp).await.unwrap();
        assert_eq!(read_all(&mut build).await, resp);
        served.await.unwrap();

        let mut got = std::collections::BTreeMap::new();
        for _ in 0..4 {
            let mut s = h.inputs.recv().await.unwrap();
            let (request, body) = receive(&mut s).await;
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            assert_eq!(
                http::values(&request.fields, "trailer").next(),
                Some(&b"Warden-Hash"[..])
            );
            let path = request.target.clone();
            got.insert(path, body);
        }
        let base = "/v1/captures/001-POST-example.test-up-x";
        let want: std::collections::BTreeMap<String, Vec<u8>> = [
            (base.to_owned(), b"ok".to_vec()),
            (format!("{base}.request-body"), b"abc".to_vec()),
            (
                format!("{base}.request-headers"),
                req[..req.len() - 3].to_vec(),
            ),
            (format!("{base}.response-headers"), resp[..resp.len() - 2].to_vec()),
        ]
        .into_iter()
        .collect();
        assert_eq!(got, want);
    });
}

#[test]
fn a_target_in_absolute_form_goes_upstream_with_its_own_host() {
    let request = |head: &str| http::read_request(head.as_bytes()).unwrap().unwrap().0;
    let r = request(
        "GET http://origin.test:81/p HTTP/1.1\r\nHost: artifacts\r\nX: 1\r\nhost: b\r\n\r\n",
    );
    let t = target(&r, None).unwrap();
    assert_eq!(t.authority.as_deref(), Some("origin.test:81"));
    assert_eq!(
        String::from_utf8(super::upstream_head(&r, &t.path, t.authority.as_deref())).unwrap(),
        "GET /p HTTP/1.1\r\nHost: origin.test:81\r\nX: 1\r\n\r\n"
    );
    // In origin form the head goes as it came, but for its target.
    let r = request("GET /p HTTP/1.1\r\nHost: origin.test\r\nX: 1\r\n\r\n");
    let t = target(&r, None).unwrap();
    assert_eq!(
        super::upstream_head(&r, &t.path, t.authority.as_deref()),
        r.block.as_bytes()
    );
}

#[test]
fn each_reply_is_flushed_before_the_next_request_and_at_the_end() {
    // A stream that holds what is written until it is flushed, as a TLS
    // stream holds what its connection could not take yet.
    runtime().block_on(async {
        let h = harness().await;
        let (mut build, far) = tokio::io::duplex(1 << 16);
        let proxy = Arc::clone(&h.proxy);
        let served = tokio::spawn(async move {
            let held = tokio::io::BufWriter::with_capacity(1 << 20, far);
            let mut conn = Conn::new(Box::new(held));
            proxy.serve(&mut conn, None).await;
        });
        let ok = super::reply(200, "ok", false);
        build
            .write_all(b"GET /heartbeat HTTP/1.1\r\nHost: artifacts\r\n\r\n")
            .await
            .unwrap();
        assert_eq!(
            within("the first 200", read_n(&mut build, ok.len())).await,
            ok
        );
        build
            .write_all(b"GET /heartbeat HTTP/1.1\r\nHost: artifacts\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let last = within("the last reply", read_all(&mut build)).await;
        assert!(last.starts_with(b"HTTP/1.1 200 "), "{last:?}");
        served.await.unwrap();
    });
}
