use std::sync::Arc;
use std::time::Duration;

use blake2::Blake2b256;
use sha2::Digest as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use super::{Body, Client, Head, Http1, Transport as _};
use crate::http::{self, Chunked, Framing};
use crate::io::{BoxFuture, BoxStream, Dialer};
use crate::ledger::writer::{FailClosed, Writer};
use crate::ledger::{self, Ledger, Metadata};
use crate::log::{Lines, Log};

/// A dialer whose every stream's other end goes to the test.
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

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap()
}

type Streams = mpsc::UnboundedReceiver<DuplexStream>;

fn client(token: Option<&str>) -> (Client, Streams) {
    let (client, streams, _) = client_logged(token);
    (client, streams)
}

/// A client, and the log it writes its failures to.
fn client_logged(token: Option<&str>) -> (Client, Streams, Arc<Lines>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let transport = Http1::new(
        Arc::new(Memory(tx)),
        "collector".into(),
        8080,
        "/base".into(),
    );
    let log = Arc::new(Lines::default());
    let logged = Arc::clone(&log) as Arc<dyn Log>;
    let client = Client::new(Arc::new(transport), token.map(Into::into), logged);
    (client, rx, log)
}

/// A request as the collector read it: its head, its body with the
/// transfer coding removed, and its trailer block.
struct Received {
    head: http::Request,
    body: Vec<u8>,
    trailers: Vec<u8>,
}

async fn receive_head(s: &mut DuplexStream) -> (http::Request, Vec<u8>) {
    let mut buf = Vec::new();
    loop {
        if let Some((head, len)) = http::read_request(&buf).unwrap() {
            return (head, buf.split_off(len));
        }
        let mut chunk = [0; 4096];
        let n = s.read(&mut chunk).await.unwrap();
        assert!(n > 0, "the request ended in its head");
        buf.extend_from_slice(&chunk[..n]);
    }
}

async fn receive(s: &mut DuplexStream) -> Received {
    let (head, mut buf) = receive_head(s).await;
    let mut body = Vec::new();
    let mut trailers = Vec::new();
    match http::request_framing(&head).unwrap() {
        Framing::Empty => {}
        Framing::Length(n) => {
            while (buf.len() as u64) < n {
                let mut chunk = [0; 4096];
                let got = s.read(&mut chunk).await.unwrap();
                buf.extend_from_slice(&chunk[..got]);
            }
            body = buf;
        }
        Framing::Chunked => {
            let mut decoder = Chunked::new();
            loop {
                let progress = decoder.decode(&buf, &mut body).unwrap();
                buf.drain(..progress.consumed);
                if let Some(end) = progress.end {
                    trailers = end.map(|b| b.as_bytes().to_vec()).unwrap_or_default();
                    break;
                }
                let mut chunk = [0; 4096];
                let got = s.read(&mut chunk).await.unwrap();
                assert!(got > 0, "the request ended in its body");
                buf.extend_from_slice(&chunk[..got]);
            }
        }
        Framing::UntilClose => unreachable!(),
    }
    Received {
        head,
        body,
        trailers,
    }
}

async fn reply(s: &mut DuplexStream, response: &str) {
    s.write_all(response.as_bytes()).await.unwrap();
}

const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";

fn field(r: &http::Request, name: &str) -> Option<String> {
    http::values(&r.fields, name)
        .next()
        .map(|v| String::from_utf8(v.to_vec()).unwrap())
}

#[test]
fn an_upload_streams_chunks_and_ends_with_its_hash() {
    runtime().block_on(async {
        let (client, mut streams) = client(Some("tok"));
        let collector = tokio::spawn(async move {
            let mut s = streams.recv().await.unwrap();
            let got = receive(&mut s).await;
            reply(&mut s, OK).await;
            got
        });
        let mut upload = client.upload("/v1/captures/c", true).await.unwrap();
        upload.send(b"hello ".to_vec()).await.unwrap();
        upload.send(b"world".to_vec()).await.unwrap();
        upload.finish().await.unwrap();

        let got = collector.await.unwrap();
        assert!(
            got.head
                .block
                .as_bytes()
                .starts_with(b"PUT /base/v1/captures/c HTTP/1.1\r\nHost: collector:8080\r\n")
        );
        assert_eq!(field(&got.head, "authorization").unwrap(), "Bearer tok");
        assert_eq!(field(&got.head, "trailer").unwrap(), "Warden-Hash");
        assert_eq!(field(&got.head, "transfer-encoding").unwrap(), "chunked");
        assert_eq!(got.body, b"hello world");
        let hash = crate::hex::lower(&Blake2b256::digest(b"hello world"));
        assert_eq!(
            String::from_utf8(got.trailers).unwrap(),
            format!("Warden-Hash: {hash}\r\n\r\n")
        );
    });
}

#[test]
fn only_200_stores_an_output_and_no_redirect_is_followed() {
    runtime().block_on(async {
        let (client, mut streams) = client(None);
        let collector = tokio::spawn(async move {
            let mut heads = Vec::new();
            for answer in [
                OK,
                "HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n",
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: /elsewhere\r\nContent-Length: 0\r\n\r\n",
            ] {
                let mut s = streams.recv().await.unwrap();
                let got = receive(&mut s).await;
                reply(&mut s, answer).await;
                heads.push(got);
            }
            assert!(streams.recv().await.is_none(), "a redirect was followed");
            heads
        });
        client
            .store("PUT", "/v1/environment", "", b"payload".to_vec())
            .await
            .unwrap();
        let err = client
            .store("POST", "/v1/output", "", b"x".to_vec())
            .await
            .unwrap_err();
        assert!(err.ends_with("answered 201"), "{err}");
        let err = client
            .store("POST", "/v1/output", "", b"x".to_vec())
            .await
            .unwrap_err();
        assert!(err.ends_with("answered 307"), "{err}");
        drop(client);

        let got = collector.await.unwrap();
        assert_eq!(got[0].body, b"payload");
        assert_eq!(field(&got[0].head, "content-length").unwrap(), "7");
        assert_eq!(field(&got[0].head, "content-type"), None);
        assert_eq!(field(&got[0].head, "authorization"), None);
    });
}

#[test]
fn a_signal_takes_200_or_204_and_waits_at_most_15_seconds() {
    runtime().block_on(async {
        let (client, mut streams, log) = client_logged(None);
        let collector = tokio::spawn(async move {
            let mut s = streams.recv().await.unwrap();
            let ready = receive(&mut s).await;
            reply(&mut s, "HTTP/1.1 204 No Content\r\n\r\n").await;
            let mut s = streams.recv().await.unwrap();
            let complete = receive(&mut s).await;
            // No reply: the relay stops waiting.
            tokio::time::sleep(Duration::from_secs(60)).await;
            (ready, complete)
        });
        client.signal("/v1/ready", None).await.unwrap();
        let start = tokio::time::Instant::now();
        let err = client
            .signal("/v1/complete", Some(b"{}".to_vec()))
            .await
            .unwrap_err();
        assert_eq!(start.elapsed(), Duration::from_secs(15));
        assert!(err.contains("no reply within 15 s"), "{err}");
        // The failure is logged; the delivered signal is not.
        assert_eq!(
            log.lines(),
            ["Warn collector: /v1/complete: no reply within 15 s"]
        );

        let (ready, complete) = collector.await.unwrap();
        assert!(
            ready
                .head
                .block
                .as_bytes()
                .starts_with(b"POST /base/v1/ready ")
        );
        assert_eq!(field(&ready.head, "content-length").unwrap(), "0");
        assert_eq!(complete.body, b"{}");
        assert_eq!(
            field(&complete.head, "content-type").unwrap(),
            "application/json"
        );
    });
}

#[test]
fn an_input_streams_its_body_and_another_status_is_its_absence() {
    runtime().block_on(async {
        let (client, mut streams, log) = client_logged(None);
        tokio::spawn(async move {
            let mut s = streams.recv().await.unwrap();
            receive(&mut s).await;
            reply(
                &mut s,
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nWarden-Context: list\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n",
            )
            .await;
            let mut s = streams.recv().await.unwrap();
            receive(&mut s).await;
            reply(&mut s, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await;
        });
        let mut input = client.fetch("/v1/context/").await.unwrap();
        assert_eq!(input.field("warden-context"), Some(&b"list"[..]));
        let mut body = Vec::new();
        while let Some(chunk) = input.chunk().await.unwrap() {
            body.extend(chunk);
        }
        assert_eq!(body, b"abcde");
        let err = client.fetch("/v1/build-script").await.unwrap_err();
        assert!(err.ends_with("answered 404"), "{err}");
        // An input's absence is no failure of the collector's.
        assert_eq!(log.lines(), Vec::<String>::new());
    });
}

#[test]
fn a_reply_that_comes_before_finish_but_after_the_body_is_the_reply() {
    runtime().block_on(async {
        let (tx, mut streams) = mpsc::unbounded_channel();
        let transport = Http1::new(Arc::new(Memory(tx)), "collector".into(), 80, String::new());
        let collector = tokio::spawn(async move {
            for _ in 0..2 {
                let mut s = streams.recv().await.unwrap();
                receive(&mut s).await;
                reply(&mut s, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").await;
            }
        });
        // A body of none, then a body of known length sent whole: the
        // reply is read before `finish` is called, as a fast collector's is.
        for body in [None, Some(b"payload".to_vec())] {
            let head = Head {
                method: "GET",
                path: "/v1/context/plain.txt".into(),
                fields: Vec::new(),
                body: body
                    .as_ref()
                    .map_or(Body::Empty, |b| Body::Length(b.len() as u64)),
            };
            let mut exchange = transport.open(head).await.unwrap();
            if let Some(body) = body {
                exchange.send(body).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            let mut response = exchange.finish(Vec::new()).await.unwrap();
            assert_eq!(response.status, 200);
            assert_eq!(response.chunk().await.unwrap(), Some(b"ok".to_vec()));
        }
        collector.await.unwrap();
    });
}

fn ledger() -> (Ledger, Vec<u8>) {
    Ledger::start(ledger::signer("ed25519-sha512", &[7; 32]).unwrap(), None)
}

#[test]
fn the_writer_sends_each_record_in_order_and_waits_for_the_reply() {
    runtime().block_on(async {
        let (client, mut streams) = client(None);
        let collector = tokio::spawn(async move {
            let mut s = streams.recv().await.unwrap();
            let got = receive(&mut s).await;
            reply(&mut s, OK).await;
            got
        });
        let failed = Arc::new(FailClosed::default());
        let upload = client.upload("/v1/ledger", false).await.unwrap();
        let (l, header) = ledger();
        let writer = Writer::start(
            l,
            header,
            upload,
            Arc::clone(&failed),
            Arc::new(Lines::default()),
        );
        let meta = Metadata::http_open("GET", "http://example.test/", "HTTP/1.1");
        let channel = writer.open(Some(meta.clone())).await.unwrap();
        writer
            .record(ledger::Kind::Close, &channel, ledger::Payload::NONE, None)
            .await
            .unwrap();
        writer.finish().await.unwrap();
        assert_eq!(failed.cause(), None);
        assert!(writer.open(None).await.is_err());

        // The same records, written by a ledger with the same key.
        let (mut l, mut want) = ledger();
        let (channel, open) = l.open(Some(&meta));
        want.extend(open);
        want.extend(l.record(ledger::Kind::Close, &channel, &ledger::Payload::NONE, None));
        let got = collector.await.unwrap();
        assert!(
            got.head
                .block
                .as_bytes()
                .starts_with(b"PUT /base/v1/ledger ")
        );
        assert_eq!(field(&got.head, "trailer"), None);
        assert_eq!(got.body, want);
        assert_eq!(got.trailers, b"");
    });
}

#[test]
fn an_early_reply_fails_the_ledger_closed_with_no_record_asked_for() {
    runtime().block_on(async {
        let (client, mut streams, collector_log) = client_logged(None);
        let collector = tokio::spawn(async move {
            let mut s = streams.recv().await.unwrap();
            receive_head(&mut s).await;
            reply(
                &mut s,
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n",
            )
            .await;
            s
        });
        let failed = Arc::new(FailClosed::default());
        let upload = client.upload("/v1/ledger", false).await.unwrap();
        let (l, header) = ledger();
        let log = Arc::new(Lines::default());
        let logged = Arc::clone(&log) as Arc<dyn Log>;
        let writer = Writer::start(l, header, upload, Arc::clone(&failed), logged);
        let _s = collector.await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;

        let cause = failed.cause().unwrap();
        assert!(
            cause.contains("answered 500 before the body ended"),
            "{cause}"
        );
        let err = writer.open(None).await.unwrap_err();
        assert!(err.starts_with("ledger stream failed: "), "{err}");
        let err = writer.finish().await.unwrap_err();
        assert!(err.starts_with("ledger stream failed: "), "{err}");
        // The collector's failure, once, and the fail-closed state.
        assert_eq!(collector_log.lines(), [format!("Warn collector: {cause}")]);
        assert_eq!(
            log.lines(),
            [format!(
                "Error ledger stream failed: {cause}: everything recordable is refused"
            )]
        );
    });
}

#[test]
fn a_reset_or_another_status_at_the_end_fails_the_ledger() {
    runtime().block_on(async {
        let (client, mut streams) = client(None);
        tokio::spawn(async move {
            let mut s = streams.recv().await.unwrap();
            receive(&mut s).await;
            reply(
                &mut s,
                "HTTP/1.1 507 Insufficient Storage\r\nContent-Length: 0\r\n\r\n",
            )
            .await;
            let s = streams.recv().await.unwrap();
            drop(s);
        });
        let failed = Arc::new(FailClosed::default());
        let upload = client.upload("/v1/ledger", false).await.unwrap();
        let (l, header) = ledger();
        let writer = Writer::start(
            l,
            header,
            upload,
            Arc::clone(&failed),
            Arc::new(Lines::default()),
        );
        let err = writer.finish().await.unwrap_err();
        assert!(err.ends_with("answered 507"), "{err}");
        assert!(failed.cause().is_some());

        let failed = Arc::new(FailClosed::default());
        let upload = client.upload("/v1/ledger", false).await.unwrap();
        let (l, header) = ledger();
        let writer = Writer::start(
            l,
            header,
            upload,
            Arc::clone(&failed),
            Arc::new(Lines::default()),
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(failed.cause().is_some());
        assert!(writer.open(None).await.is_err());
    });
}

mod tunnel {
    use std::sync::Arc;
    use std::time::Duration;

    use bytes::Bytes;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::super::Client;
    use super::super::tunnel::Tunnel;
    use super::runtime;
    use crate::io::BoxStream;
    use crate::log::Lines;

    /// A tunnel whose other end is an HTTP/2 server the test drives.
    async fn tunnel() -> (
        Client,
        Arc<Tunnel>,
        h2::server::Connection<tokio::io::DuplexStream, Bytes>,
    ) {
        let (near, far) = tokio::io::duplex(1 << 16);
        let server = tokio::spawn(h2::server::handshake(far));
        let tunnel = Tunnel::start(Box::new(near) as BoxStream, Vec::new())
            .await
            .unwrap();
        let server = server.await.unwrap().unwrap();
        let transport: Arc<dyn super::super::Transport> = tunnel.clone();
        let client = Client::new(transport, Some("tok".into()), Arc::new(Lines::default()));
        (client, tunnel, server)
    }

    #[test]
    fn an_upload_goes_over_the_tunnel_with_its_trailer() {
        runtime().block_on(async {
            let (client, _tunnel, mut server) = tunnel().await;
            let collector = tokio::spawn(async move {
                let (request, mut respond) = server.accept().await.unwrap().unwrap();
                // The connection is driven by accepting, here in a task.
                tokio::spawn(async move { while server.accept().await.is_some() {} });
                let (parts, mut body) = request.into_parts();
                let mut got = Vec::new();
                while let Some(data) = body.data().await {
                    let data = data.unwrap();
                    body.flow_control().release_capacity(data.len()).unwrap();
                    got.extend_from_slice(&data);
                }
                let trailers = body.trailers().await.unwrap().unwrap();
                let response = ::http::Response::builder().status(200).body(()).unwrap();
                respond.send_response(response, true).unwrap();
                (parts, got, trailers)
            });
            let mut upload = client.upload("/v1/captures/c", true).await.unwrap();
            upload.send(vec![b'x'; 100_000]).await.unwrap();
            upload.finish().await.unwrap();

            let (parts, got, trailers) = collector.await.unwrap();
            assert_eq!(parts.method, "PUT");
            assert_eq!(parts.uri, "http://collector.tunnel/v1/captures/c");
            assert_eq!(parts.headers["authorization"], "Bearer tok");
            assert_eq!(parts.headers["trailer"], "Warden-Hash");
            assert_eq!(got, vec![b'x'; 100_000]);
            assert_eq!(trailers["warden-hash"].len(), 64);
        });
    }

    #[test]
    fn an_input_streams_back_over_the_tunnel() {
        runtime().block_on(async {
            let (client, _tunnel, mut server) = tunnel().await;
            tokio::spawn(async move {
                let (request, mut respond) = server.accept().await.unwrap().unwrap();
                assert_eq!(request.uri().path(), "/v1/build-script");
                let response = ::http::Response::builder().status(200).body(()).unwrap();
                let mut body = respond.send_response(response, false).unwrap();
                body.send_data(Bytes::from_static(b"echo hi"), true)
                    .unwrap();
                server.accept().await
            });
            let mut input = client.fetch("/v1/build-script").await.unwrap();
            let mut got = Vec::new();
            while let Some(chunk) = input.chunk().await.unwrap() {
                got.extend(chunk);
            }
            assert_eq!(got, b"echo hi");
        });
    }

    #[test]
    fn a_closed_tunnel_ends_every_exchange() {
        runtime().block_on(async {
            let (client, tunnel, server) = tunnel().await;
            drop(server);
            tokio::time::sleep(Duration::from_millis(10)).await;
            assert!(tunnel.ended().is_some());
            assert!(client.signal("/v1/ready", None).await.is_err());
        });
    }

    #[test]
    fn bytes_read_past_the_upgrade_come_first() {
        runtime().block_on(async {
            let (near, mut far) = tokio::io::duplex(1 << 10);
            let mut prefixed = super::super::tunnel::prefixed(Box::new(near), b"ab".to_vec());
            far.write_all(b"cd").await.unwrap();
            drop(far);
            let mut got = Vec::new();
            prefixed.read_to_end(&mut got).await.unwrap();
            assert_eq!(got, b"abcd");
        });
    }
}
