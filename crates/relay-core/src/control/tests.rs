use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::{Control, MAX_OUTPUT};
use crate::collector::{Client, Http1};
use crate::http::{self, Chunked};
use crate::io::{BoxFuture, BoxStream, Dialer};
use crate::ledger::writer::FailClosed;
use crate::log::Lines;
use crate::proxy::{Complete, Conn, TEXT, head_bytes, reply, reply_bytes};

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

#[derive(Default)]
struct Done(Mutex<Vec<(i64, Option<String>)>>);

impl Complete for Done {
    fn complete(&self, code: i64, error: Option<String>) -> BoxFuture<'_, ()> {
        self.0.lock().unwrap().push((code, error));
        Box::pin(async {})
    }
}

/// A control plane, its completions, and its collector's ends.
type Harness = (
    Arc<Control>,
    Arc<Done>,
    mpsc::UnboundedReceiver<DuplexStream>,
);

fn control(limit: u64) -> Harness {
    control_failing(limit, Arc::default())
}

fn control_failing(limit: u64, failed: Arc<FailClosed>) -> Harness {
    let (tx, rx) = mpsc::unbounded_channel();
    let transport = Http1::new(Arc::new(Memory(tx)), "collector".into(), 80, String::new());
    let client = Client::new(Arc::new(transport), None, Arc::new(Lines::default()));
    let done = Arc::new(Done::default());
    let complete = Arc::clone(&done) as Arc<dyn Complete>;
    let control = Control::new(client, b"PEM\n".to_vec(), complete, failed, limit);
    (Arc::new(control), done, rx)
}

fn connect(control: &Arc<Control>) -> (DuplexStream, JoinHandle<()>) {
    let (near, far) = tokio::io::duplex(1 << 16);
    let control = Arc::clone(control);
    let served = tokio::spawn(async move {
        control.serve(&mut Conn::new(Box::new(far))).await;
    });
    (near, served)
}

async fn read_n(s: &mut DuplexStream, n: usize) -> Vec<u8> {
    let mut out = vec![0; n];
    s.read_exact(&mut out).await.unwrap();
    out
}

async fn read_all(s: &mut DuplexStream) -> Vec<u8> {
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    out
}

/// A request at the collector's end: its head and its chunked body.
async fn receive(s: &mut DuplexStream) -> (http::Request, Vec<u8>) {
    let mut buf = Vec::new();
    let mut chunk = [0; 4096];
    let request = loop {
        if let Some((request, len)) = http::read_request(&buf).unwrap() {
            buf.drain(..len);
            break request;
        }
        let n = s.read(&mut chunk).await.unwrap();
        assert!(n > 0);
        buf.extend_from_slice(&chunk[..n]);
    };
    let mut body = Vec::new();
    let mut decoder = Chunked::new();
    loop {
        let progress = decoder.decode(&buf, &mut body).unwrap();
        buf.drain(..progress.consumed);
        if progress.end.is_some() {
            return (request, body);
        }
        let n = s.read(&mut chunk).await.unwrap();
        assert!(n > 0);
        buf.extend_from_slice(&chunk[..n]);
    }
}

#[test]
fn health_ca_and_complete_answer_and_the_rest_is_404_or_405() {
    runtime().block_on(async {
        let (control, done, _) = control(MAX_OUTPUT);
        let (mut build, served) = connect(&control);
        let cases: [(&str, Vec<u8>); 8] = [
            ("GET /health", reply_bytes(200, TEXT, b"ok", false)),
            // A HEAD gets the head alone, its length kept: the next
            // request's reply follows it at once.
            ("HEAD /health", head_bytes(200, TEXT, 2, false)),
            (
                "HEAD /ca.pem",
                head_bytes(200, "application/x-pem-file", 4, false),
            ),
            (
                "GET /ca.pem",
                reply_bytes(200, "application/x-pem-file", b"PEM\n", false),
            ),
            ("GET /v1/output", reply(405, "POST only", false)),
            ("PUT /v1/complete", reply(405, "POST only", false)),
            (
                "POST /v1/complete?code=-3",
                reply_bytes(200, TEXT, b"", false),
            ),
            ("GET /v1/other", reply(404, "not found", false)),
        ];
        for (line, want) in cases {
            let req = format!("{line} HTTP/1.1\r\nHost: 10.0.0.1:8300\r\n\r\n");
            build.write_all(req.as_bytes()).await.unwrap();
            assert_eq!(read_n(&mut build, want.len()).await, want, "{line}");
        }
        drop(build);
        served.await.unwrap();
        assert_eq!(*done.0.lock().unwrap(), [(-3, None)]);
    });
}

#[test]
fn output_is_forwarded_within_one_budget_and_the_crossing_request_is_cut() {
    assert_eq!(MAX_OUTPUT, 268_435_456);
    runtime().block_on(async {
        let (control, _, mut collector) = control(10);
        let (mut build, served) = connect(&control);
        let post = |body: &str| {
            format!(
                "POST /v1/output HTTP/1.1\r\nHost: x\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
        };
        build.write_all(post("first\n").as_bytes()).await.unwrap();
        let mut s = collector.recv().await.unwrap();
        let (request, body) = receive(&mut s).await;
        assert!(request.block.as_bytes().starts_with(b"POST /v1/output HTTP/1.1\r\n"));
        assert_eq!(
            http::values(&request.fields, "content-type").next(),
            Some(&b"text/plain"[..])
        );
        assert_eq!(body, b"first\n");
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        let ok = reply_bytes(200, TEXT, b"", false);
        assert_eq!(read_n(&mut build, ok.len()).await, ok);

        // Four bytes are left: the next request is cut there.
        build.write_all(post("second\n").as_bytes()).await.unwrap();
        let mut s = collector.recv().await.unwrap();
        let (_, body) = receive(&mut s).await;
        assert_eq!(body, b"seco");
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        let exceeded = reply(413, "output limit exceeded", true);
        assert_eq!(read_all(&mut build).await, exceeded);
        served.await.unwrap();

        // Then nothing more goes.
        let (mut build, served) = connect(&control);
        build.write_all(post("third\n").as_bytes()).await.unwrap();
        assert_eq!(read_all(&mut build).await, exceeded);
        served.await.unwrap();
        assert!(collector.try_recv().is_err());
    });
}

#[test]
fn output_the_collector_refuses_is_a_500_that_says_why() {
    runtime().block_on(async {
        let (control, _, mut collector) = control(MAX_OUTPUT);
        let (mut build, served) = connect(&control);
        build
            .write_all(b"POST /v1/output HTTP/1.1\r\nHost: x\r\nContent-Length: 1\r\n\r\nx")
            .await
            .unwrap();
        let mut s = collector.recv().await.unwrap();
        receive(&mut s).await;
        s.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        let got = read_all(&mut build).await;
        served.await.unwrap();
        let text = String::from_utf8(got).unwrap();
        assert!(text.starts_with("HTTP/1.1 500 "), "{text}");
        assert!(text.contains("/v1/output: "), "{text}");
        assert!(text.ends_with("503\n"), "{text}");
    });
}

#[test]
fn after_a_ledger_failure_output_gets_503_and_health_still_answers() {
    runtime().block_on(async {
        let failed = Arc::new(FailClosed::default());
        failed.fail("reset".into());
        let (control, _, mut collector) = control_failing(MAX_OUTPUT, failed);
        let (mut build, served) = connect(&control);
        build
            .write_all(b"GET /health HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        let ok = reply_bytes(200, TEXT, b"ok", false);
        assert_eq!(read_n(&mut build, ok.len()).await, ok);
        build
            .write_all(b"POST /v1/output HTTP/1.1\r\nHost: x\r\nContent-Length: 1\r\n\r\nx")
            .await
            .unwrap();
        assert_eq!(
            read_all(&mut build).await,
            reply(503, "ledger unavailable", true)
        );
        served.await.unwrap();
        assert!(collector.try_recv().is_err());
    });
}
