use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::{Activity, Conn, Gates, Proxy, Target, Upstream, target};
use crate::collector::{Client, Http1};
use crate::http::{self, Chunked, HeaderBlock};
use crate::io::{BoxFuture, BoxStream, Dialer};
use crate::ledger::writer::{FailClosed, Writer};
use crate::ledger::{self, Hasher, Kind, Ledger, Metadata, Payload};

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
            port,
            path: String::new(),
            url: String::new(),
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

struct Harness {
    proxy: Arc<Proxy>,
    writer: Writer,
    gates: Arc<Gates>,
    activity: Arc<Count>,
    upstreams: mpsc::UnboundedReceiver<Dialed>,
    collector: JoinHandle<Vec<u8>>,
}

fn key() -> Box<dyn ledger::Signer> {
    ledger::signer("ed25519-sha512", &[7; 32]).unwrap()
}

async fn harness() -> Harness {
    let (tx, mut streams) = mpsc::unbounded_channel();
    let transport = Http1::new(Arc::new(Memory(tx)), "collector".into(), 80, String::new());
    let client = Client::new(Arc::new(transport), None);
    let collector = tokio::spawn(async move { collect(streams.recv().await.unwrap()).await });
    let failed = Arc::new(FailClosed::default());
    let upload = client.upload("/v1/ledger", false).await.unwrap();
    let (l, header) = Ledger::start(key(), None);
    let writer = Writer::start(l, header, upload, Arc::clone(&failed));
    let gates = Gates::new(failed);
    let (tx, upstreams) = mpsc::unbounded_channel();
    let activity = Arc::new(Count::default());
    let proxy = Proxy::new(
        writer.clone(),
        Arc::clone(&gates),
        Arc::new(Memory(tx)),
        Arc::clone(&activity) as Arc<dyn Activity>,
    );
    Harness {
        proxy: Arc::new(proxy),
        writer,
        gates,
        activity,
        upstreams,
        collector,
    }
}

impl Harness {
    /// A build connection served by the proxy: the build's end.
    fn connect(&self, sni: Option<&'static str>) -> (DuplexStream, JoinHandle<()>) {
        let (near, far) = tokio::io::duplex(1 << 16);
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
        h.gates.complete();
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
        gates.complete();
        assert_eq!(gates.refusal(), Some("build complete"));
        assert_eq!(Gates::new(Arc::default()).refusal(), None);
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

        for host in ["artifacts", "CWD.", "artifacts:80"] {
            let (mut build, served) = h.connect(None);
            let req = format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n");
            build.write_all(req.as_bytes()).await.unwrap();
            let got = read_all(&mut build).await;
            assert!(got.starts_with(b"HTTP/1.1 404 "), "{host}");
            served.await.unwrap();
        }
        assert!(h.upstreams.try_recv().is_err());
        assert_eq!(h.ledger().await, expected(&[]));
    });
}

#[test]
fn a_request_is_routed_by_its_absolute_url_its_host_or_the_server_name() {
    let request = |head: &str| http::read_request(head.as_bytes()).unwrap().unwrap().0;
    let place = |t: &Target| (t.tls, t.host.clone(), t.port, t.path.clone(), t.url.clone());
    let cases = [
        (
            "GET HTTPS://example.test:8443 HTTP/1.1\r\nHost: x\r\n\r\n",
            None,
            (true, "example.test", 8443, "/", "HTTPS://example.test:8443"),
        ),
        (
            "GET http://[::1]/p HTTP/1.1\r\n\r\n",
            None,
            (false, "[::1]", 80, "/p", "http://[::1]/p"),
        ),
        (
            "GET /p HTTP/1.0\r\nHost: example.test:81\r\n\r\n",
            None,
            (false, "example.test", 81, "/p", "http://example.test:81/p"),
        ),
        (
            "GET /p HTTP/1.1\r\nHost: other.test\r\n\r\n",
            Some("sni.test"),
            (true, "sni.test", 443, "/p", "https://sni.test/p"),
        ),
    ];
    for (head, sni, (tls, host, port, path, url)) in cases {
        let t = target(&request(head), sni).unwrap();
        assert_eq!(
            place(&t),
            (tls, host.into(), port, path.into(), url.into()),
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
