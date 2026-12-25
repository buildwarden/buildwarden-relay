use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use super::{Completion, Heartbeat, complete_body};
use crate::clock::Clock;
use crate::collector::{Client, Http1};
use crate::http::{self, Chunked, Framing};
use crate::io::{BoxFuture, BoxStream, Dialer};
use crate::ledger::writer::{FailClosed, Writer};
use crate::ledger::{self, Ledger};
use crate::log::{Lines, Log};
use crate::proxy::{Activity, Complete, Gates};
use crate::tls::{Authority, Interceptor, der};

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

fn client() -> (Client, mpsc::UnboundedReceiver<DuplexStream>) {
    let (client, rx, _) = client_logged();
    (client, rx)
}

/// A client, and the log it and the completion write to.
fn client_logged() -> (Client, mpsc::UnboundedReceiver<DuplexStream>, Arc<Lines>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let transport = Http1::new(Arc::new(Memory(tx)), "collector".into(), 80, String::new());
    let log = Arc::new(Lines::default());
    let logged = Arc::clone(&log) as Arc<dyn Log>;
    (Client::new(Arc::new(transport), None, logged), rx, log)
}

/// A request at the collector's end: its head and its body, decoded.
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
    match http::request_framing(&request).unwrap() {
        Framing::Length(n) => {
            while (buf.len() as u64) < n {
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

const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";

#[test]
fn the_completion_body_is_the_three_members_with_the_error_escaped() {
    assert_eq!(
        complete_body(-2, "a \"b\"\\\n\u{1}"),
        b"{\"exit_code\":-2,\"message\":\"\",\"error\":\"a \\\"b\\\"\\\\\\n\\u0001\"}"
    );
    let parsed = crate::json::parse(&complete_body(7, "x")).unwrap();
    assert_eq!(parsed.kind(), "an object");
}

#[test]
fn a_beat_goes_every_2_seconds_while_the_build_was_active_within_4() {
    runtime().block_on(async {
        let (client, mut collector) = client();
        let heartbeat = Arc::new(Heartbeat::default());
        let beats = Arc::new(std::sync::Mutex::new(Vec::new()));
        let start = tokio::time::Instant::now();
        let seen = Arc::clone(&beats);
        tokio::spawn(async move {
            while let Some(mut s) = collector.recv().await {
                let (request, _) = receive(&mut s).await;
                assert!(request.block.as_bytes().starts_with(b"POST /v1/heartbeat "));
                seen.lock().unwrap().push(start.elapsed());
                s.write_all(OK).await.unwrap();
            }
        });
        let running = Arc::clone(&heartbeat);
        tokio::spawn(async move { running.run(&client).await });

        // No beat before any activity.
        tokio::time::sleep(Duration::from_millis(5_100)).await;
        assert!(beats.lock().unwrap().is_empty());
        heartbeat.touch();
        tokio::time::sleep(Duration::from_secs(10)).await;
        let got: Vec<u64> = beats
            .lock()
            .unwrap()
            .iter()
            .map(Duration::as_secs)
            .collect();
        // Active at 5.1 s: beats at 6 and 8, none at 10 (4.9 s old).
        assert_eq!(got, [6, 8]);
    });
}

struct Fixed(AtomicU64);

impl Clock for Fixed {
    fn now(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

#[test]
fn completion_finishes_the_ledger_before_it_signals_and_runs_once() {
    runtime().block_on(async {
        let (client, mut collector, log) = client_logged();
        let failed = Arc::new(FailClosed::default());
        let upload = client.upload("/v1/ledger", false).await.unwrap();
        let (l, header) =
            Ledger::start(ledger::signer("ed25519-sha512", &[7; 32]).unwrap(), None);
        let writer = Writer::start(l, header, upload, Arc::clone(&failed), Arc::new(Lines::default()));
        let gates = Gates::new(failed);
        let now = 1_800_000_000;
        let clock = Arc::new(Fixed(AtomicU64::new(now)));
        let authority = Arc::new(Authority::new(now, None).unwrap());
        let until = authority.not_after();
        let interceptor = Interceptor::new(
            authority,
            Arc::clone(&clock) as Arc<dyn Clock>,
            Box::new(|_| {}),
        );
        let completion = Completion::new(
            client,
            writer,
            Arc::clone(&gates),
            interceptor,
            Arc::clone(&clock) as Arc<dyn Clock>,
        );

        // The build ran past the CA.
        clock.0.store(until + 1, Ordering::Relaxed);
        let running = Arc::clone(&completion);
        let completed = tokio::spawn(async move {
            running.complete(1, Some("exit code \"x\" could not be read".into())).await;
        });
        let mut ledger = collector.recv().await.unwrap();
        receive(&mut ledger).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(gates.completed());
        assert!(completion.ended().is_none(), "ended before the ledger's reply");
        assert!(collector.try_recv().is_err(), "complete before the ledger's reply");
        ledger.write_all(OK).await.unwrap();

        let mut s = collector.recv().await.unwrap();
        let (request, body) = receive(&mut s).await;
        assert!(request.block.as_bytes().starts_with(b"POST /v1/complete "));
        let error = format!(
            "the build ran past the relay's CA, valid until {}; exit code \\\"x\\\" could not be read",
            der::rfc3339(until)
        );
        let want = format!("{{\"exit_code\":1,\"message\":\"\",\"error\":\"{error}\"}}");
        assert_eq!(String::from_utf8(body).unwrap(), want);
        s.write_all(OK).await.unwrap();
        completed.await.unwrap();

        // A ledger finished and acknowledged and a completion delivered: a
        // stop then exits 0, whatever the build's own errors.
        assert_eq!(completion.ended(), Some(Ok(())));
        assert_eq!(
            log.lines(),
            ["Info completed with exit code 1: the ledger finished and acknowledged, the completion delivered"]
        );

        // Once only.
        completion.complete(0, None).await;
        assert_eq!(completion.ended(), Some(Ok(())));
        assert!(collector.try_recv().is_err());
    });
}

#[test]
fn a_failed_ledger_is_named_in_the_completion_and_in_how_it_ended() {
    runtime().block_on(async {
        let (client, mut collector) = client();
        let failed = Arc::new(FailClosed::default());
        let upload = client.upload("/v1/ledger", false).await.unwrap();
        let (l, header) = Ledger::start(ledger::signer("ed25519-sha512", &[7; 32]).unwrap(), None);
        let writer = Writer::start(
            l,
            header,
            upload,
            Arc::clone(&failed),
            Arc::new(Lines::default()),
        );
        let gates = Gates::new(failed);
        let now = 1_800_000_000;
        let clock: Arc<dyn Clock> = Arc::new(Fixed(AtomicU64::new(now)));
        let authority = Arc::new(Authority::new(now, None).unwrap());
        let interceptor = Interceptor::new(authority, Arc::clone(&clock), Box::new(|_| {}));
        let completion = Completion::new(client, writer, Arc::clone(&gates), interceptor, clock);

        let mut ledger = collector.recv().await.unwrap();
        let _ = ledger
            .write_all(b"HTTP/1.1 507 Insufficient Storage\r\nContent-Length: 0\r\n\r\n")
            .await;
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(gates.refusal(), Some("ledger unavailable"));

        let running = Arc::clone(&completion);
        let completed = tokio::spawn(async move { running.complete(0, None).await });
        let mut s = collector.recv().await.unwrap();
        let (_, body) = receive(&mut s).await;
        let body = String::from_utf8(body).unwrap();
        assert!(
            body.starts_with(
                "{\"exit_code\":0,\"message\":\"\",\"error\":\"ledger stream failed: "
            ),
            "{body}"
        );
        assert!(body.contains("507"), "{body}");
        s.write_all(OK).await.unwrap();
        completed.await.unwrap();
        // The completion was delivered, but the ledger was not finished.
        let ended = completion.ended().unwrap().unwrap_err();
        assert!(
            ended.starts_with("the ledger was not finished: "),
            "{ended}"
        );
    });
}

#[test]
fn a_completion_the_collector_refuses_ends_in_error() {
    runtime().block_on(async {
        let (client, mut collector, log) = client_logged();
        let failed = Arc::new(FailClosed::default());
        let upload = client.upload("/v1/ledger", false).await.unwrap();
        let (l, header) = Ledger::start(ledger::signer("ed25519-sha512", &[7; 32]).unwrap(), None);
        let writer = Writer::start(l, header, upload, Arc::clone(&failed), Arc::new(Lines::default()));
        let gates = Gates::new(failed);
        let now = 1_800_000_000;
        let clock: Arc<dyn Clock> = Arc::new(Fixed(AtomicU64::new(now)));
        let authority = Arc::new(Authority::new(now, None).unwrap());
        let interceptor = Interceptor::new(authority, Arc::clone(&clock), Box::new(|_| {}));
        let completion = Completion::new(client, writer, gates, interceptor, clock);

        let running = Arc::clone(&completion);
        let completed = tokio::spawn(async move { running.complete(0, None).await });
        let mut ledger = collector.recv().await.unwrap();
        receive(&mut ledger).await;
        ledger.write_all(OK).await.unwrap();
        let mut s = collector.recv().await.unwrap();
        receive(&mut s).await;
        s.write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        completed.await.unwrap();
        let ended = completion.ended().unwrap().unwrap_err();
        assert!(
            ended.starts_with("the completion was not delivered: "),
            "{ended}"
        );
        assert!(ended.contains("500"), "{ended}");
        // The collector's refusal, then the completion's end.
        let lines = log.lines();
        assert_eq!(
            lines[1],
            "Error completed with exit code 0: the ledger finished and acknowledged, the completion not delivered: /v1/complete: the collector answered 500"
        );
        assert_eq!(lines.len(), 2, "{lines:?}");
    });
}
