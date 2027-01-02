//! The collector client (`collector-outputs`, `collector-inputs`).
//!
//! A [`Transport`] opens one [`Exchange`] per request: the request's body
//! goes in piece by piece, and its reply comes back as a [`Response`] whose
//! body streams. The reply is read while the body is still being sent, so an
//! early reply or a failed connection is seen at once ([`Exchange::poll_reply`]):
//! that is how the ledger's request fails closed (design, Decision 12).
//!
//! [`Http1`] is the transport to a `collector_url` the relay dials itself:
//! one HTTP/1.1 connection per request, closed after its reply.
//! [`tunnel::Tunnel`] is the tunnel's: HTTP/2 over the claim endpoint's
//! upgraded stream.
//!
//! [`Client`] adds what every request carries (the bearer token, COLLOUT-9)
//! and reads replies as the protocol says: only 200 is an output stored or an
//! input given (COLLOUT-25, COLLIN-28), 200 or 204 a signal delivered
//! (COLLIN-33), and a redirect is never followed (N13). A signal's reply is
//! awaited [`SIGNAL_TIMEOUT`], an input's head [`INPUT_TIMEOUT`]; an input's
//! body streams with no limit (N14).
//!
//! Every failure is logged as `collector: <why>`, once per request: a
//! signal, an output or an upload not stored, and an input that fails other
//! than by a `404`, which is the input's absence, not a failure.

use std::future::Future as _;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use blake2::Blake2b256;
use sha2::Digest as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, ReadHalf, WriteHalf};
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;

use crate::http::{self, Chunked, Field, Framing};
use crate::io::{BoxFuture, BoxStream, Dialer};
use crate::log::{Level, Log};

/// How long a signal's reply is awaited (COLLIN-33).
pub const SIGNAL_TIMEOUT: Duration = Duration::from_secs(15);

/// How long an input's reply head is awaited; its body then streams with
/// no time limit.
pub const INPUT_TIMEOUT: Duration = Duration::from_mins(5);

/// How many pieces of a body wait between the sender and the connection.
const QUEUE: usize = 8;

/// How much is read from a connection at once.
const READ: usize = 64 << 10;

/// How a request's body is framed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Body {
    /// No body.
    Empty,
    /// A body of this many bytes.
    Length(u64),
    /// A body of no length in advance, which may end with trailers.
    Streamed,
}

/// A request's head.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    /// The method.
    pub method: &'static str,
    /// The protocol's path, starting `/v1/`, its names already encoded.
    pub path: String,
    /// Fields beyond the framing's.
    pub fields: Vec<(String, String)>,
    /// How the body is framed.
    pub body: Body,
}

/// Opens exchanges with the collector.
pub trait Transport: Send + Sync {
    /// Sends `head` and returns the exchange, its body to send.
    fn open(&self, head: Head) -> BoxFuture<'_, Result<Exchange, String>>;
}

enum Piece {
    Data(Vec<u8>),
    End(Vec<(String, String)>),
}

type Reply = Result<Response, String>;

/// Where an exchange's outcome goes: the first report wins, whether the
/// reply or a failure on either side of the connection.
#[derive(Clone)]
struct Outcome(Arc<Mutex<Option<oneshot::Sender<Reply>>>>);

impl Outcome {
    fn report(&self, reply: Reply) {
        if let Some(tx) = self.0.lock().ok().and_then(|mut s| s.take()) {
            // The exchange may be gone; then nobody waits for this.
            let _ = tx.send(reply);
        }
    }
}

/// A reply from the collector, its body streaming.
#[derive(Debug)]
pub struct Response {
    /// The status.
    pub status: u16,
    /// The header fields.
    pub fields: Vec<Field>,
    body: mpsc::Receiver<Result<Vec<u8>, String>>,
}

impl Response {
    /// The first value of the field `name`, compared without regard to case.
    #[must_use]
    pub fn field<'a>(&'a self, name: &'a str) -> Option<&'a [u8]> {
        http::values(&self.fields, name).next()
    }

    /// The body's next piece, its transfer coding removed; `None` at its end.
    ///
    /// # Errors
    ///
    /// Why the body could not be read to its end.
    pub async fn chunk(&mut self) -> Result<Option<Vec<u8>>, String> {
        self.body.recv().await.transpose()
    }
}

/// One request: its body still to send, its reply to come.
pub struct Exchange {
    pieces: Option<mpsc::Sender<Piece>>,
    /// How much of a body of known length is still to send; `None` for a
    /// streamed body, which ends only at [`Exchange::finish`].
    unsent: Option<u64>,
    reply: oneshot::Receiver<Reply>,
    replied: bool,
    reader: AbortHandle,
}

impl Drop for Exchange {
    fn drop(&mut self) {
        if !self.replied {
            self.reader.abort();
        }
    }
}

fn answered_early(status: u16) -> String {
    format!("the collector answered {status} before the body ended")
}

impl Exchange {
    fn new(
        pieces: mpsc::Sender<Piece>,
        body: Body,
        reply: oneshot::Receiver<Reply>,
        reader: AbortHandle,
    ) -> Self {
        let unsent = match body {
            Body::Empty => Some(0),
            Body::Length(n) => Some(n),
            Body::Streamed => None,
        };
        Self {
            pieces: Some(pieces),
            unsent,
            reply,
            replied: false,
            reader,
        }
    }

    /// Sends a piece of the body.
    ///
    /// # Errors
    ///
    /// The exchange has failed or has been answered.
    pub async fn send(&mut self, data: Vec<u8>) -> Result<(), String> {
        if let Some(why) = self.ended() {
            return Err(why);
        }
        let Some(pieces) = &self.pieces else {
            return Err("the body has ended".into());
        };
        let data_len = data.len() as u64;
        if pieces.send(Piece::Data(data)).await.is_err() {
            self.replied = true;
            return Err(match (&mut self.reply).await {
                Ok(Ok(r)) => answered_early(r.status),
                Ok(Err(why)) => why,
                Err(_) => "the exchange ended with no reply".into(),
            });
        }
        if let Some(unsent) = &mut self.unsent {
            *unsent = unsent.saturating_sub(data_len);
        }
        Ok(())
    }

    /// Why the exchange has ended, if it has.
    fn ended(&mut self) -> Option<String> {
        if self.replied {
            return Some("the exchange has ended".into());
        }
        match self.reply.try_recv() {
            Err(oneshot::error::TryRecvError::Empty) => None,
            Ok(reply) => {
                self.replied = true;
                Some(reply.map_or_else(|why| why, |r| answered_early(r.status)))
            }
            Err(oneshot::error::TryRecvError::Closed) => {
                self.replied = true;
                Some("the exchange ended with no reply".into())
            }
        }
    }

    /// Ready, with why, once the exchange has failed or been answered while
    /// its body is still being sent: for a request that should last, both
    /// are its failure.
    pub fn poll_reply(&mut self, cx: &mut Context<'_>) -> Poll<String> {
        if self.replied {
            return Poll::Ready("the exchange has ended".into());
        }
        std::pin::Pin::new(&mut self.reply).poll(cx).map(|reply| {
            self.replied = true;
            match reply {
                Ok(Ok(r)) => answered_early(r.status),
                Ok(Err(why)) => why,
                Err(_) => "the exchange ended with no reply".into(),
            }
        })
    }

    /// Ends the body, with `trailers` when it is streamed, and waits for the
    /// reply. A body of known length has ended once all of it is sent, so a
    /// reply that came after that, even before this call, is the reply.
    ///
    /// # Errors
    ///
    /// The exchange failed, or was answered before its body ended.
    pub async fn finish(mut self, trailers: Vec<(String, String)>) -> Result<Response, String> {
        if self.replied {
            return Err("the exchange has ended".into());
        }
        if self.unsent != Some(0)
            && let Some(why) = self.ended()
        {
            return Err(why);
        }
        if let Some(pieces) = self.pieces.take() {
            // A writer that has gone has reported why; the reply says it.
            let _ = pieces.send(Piece::End(trailers)).await;
        }
        let reply = (&mut self.reply).await;
        self.replied = true;
        reply.unwrap_or_else(|_| Err("the exchange ended with no reply".into()))
    }
}

/// The transport to a `collector_url`: HTTP/1.1, one connection per request.
pub struct Http1 {
    dialer: Arc<dyn Dialer>,
    host: String,
    port: u16,
    base_path: String,
}

impl Http1 {
    /// A transport to `host`:`port` (an IPv6 address in brackets), with the
    /// protocol's paths appended to `base_path` (COLLOUT-4).
    #[must_use]
    pub fn new(dialer: Arc<dyn Dialer>, host: String, port: u16, base_path: String) -> Self {
        Self {
            dialer,
            host,
            port,
            base_path,
        }
    }

    /// The request's head as it is written.
    fn head_bytes(&self, head: &Head) -> Vec<u8> {
        let mut lines = vec![format!(
            "{} {}{} HTTP/1.1",
            head.method, self.base_path, head.path
        )];
        if self.port == 80 {
            lines.push(format!("Host: {}", self.host));
        } else {
            lines.push(format!("Host: {}:{}", self.host, self.port));
        }
        for (name, value) in &head.fields {
            lines.push(format!("{name}: {value}"));
        }
        lines.push(match head.body {
            Body::Empty => "Content-Length: 0".to_owned(),
            Body::Length(n) => format!("Content-Length: {n}"),
            Body::Streamed => "Transfer-Encoding: chunked".to_owned(),
        });
        lines.push("Connection: close\r\n\r\n".to_owned());
        lines.join("\r\n").into_bytes()
    }
}

impl Transport for Http1 {
    fn open(&self, head: Head) -> BoxFuture<'_, Result<Exchange, String>> {
        Box::pin(async move {
            let stream = self
                .dialer
                .dial(&self.host, self.port)
                .await
                .map_err(|e| format!("dialing the collector: {e}"))?;
            let (read, write) = tokio::io::split(stream);
            let (tx, reply) = oneshot::channel();
            let outcome = Outcome(Arc::new(Mutex::new(Some(tx))));
            let (pieces, queue) = mpsc::channel(QUEUE);
            let reader = tokio::spawn(read_reply(read, head.method, outcome.clone()));
            tokio::spawn(write_request(
                write,
                self.head_bytes(&head),
                head.body,
                queue,
                outcome,
            ));
            Ok(Exchange::new(
                pieces,
                head.body,
                reply,
                reader.abort_handle(),
            ))
        })
    }
}

async fn write_request(
    mut w: WriteHalf<BoxStream>,
    head: Vec<u8>,
    body: Body,
    mut queue: mpsc::Receiver<Piece>,
    outcome: Outcome,
) {
    let fail = |e: std::io::Error| outcome.report(Err(format!("writing to the collector: {e}")));
    if let Err(e) = w.write_all(&head).await {
        return fail(e);
    }
    if body == Body::Empty {
        if let Err(e) = w.flush().await {
            fail(e);
        }
        return;
    }
    while let Some(piece) = queue.recv().await {
        let done = matches!(piece, Piece::End(_));
        let bytes = match (piece, body) {
            (Piece::Data(data), Body::Streamed) if data.is_empty() => continue,
            (Piece::Data(data), Body::Streamed) => {
                let mut out = format!("{:x}\r\n", data.len()).into_bytes();
                out.extend_from_slice(&data);
                out.extend_from_slice(b"\r\n");
                out
            }
            (Piece::Data(data), _) => data,
            (Piece::End(trailers), Body::Streamed) => {
                let mut out = b"0\r\n".to_vec();
                for (name, value) in trailers {
                    out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
                }
                out.extend_from_slice(b"\r\n");
                out
            }
            (Piece::End(_), _) => Vec::new(),
        };
        if let Err(e) = w.write_all(&bytes).await {
            return fail(e);
        }
        if done {
            if let Err(e) = w.flush().await {
                fail(e);
            }
            return;
        }
    }
}

/// Reads more of `r` into `buf`: false at the connection's end.
async fn fill(r: &mut ReadHalf<BoxStream>, buf: &mut Vec<u8>) -> Result<bool, String> {
    let mut chunk = vec![0; READ];
    let n = r
        .read(&mut chunk)
        .await
        .map_err(|e| format!("reading from the collector: {e}"))?;
    buf.extend_from_slice(&chunk[..n]);
    Ok(n > 0)
}

async fn read_reply(mut r: ReadHalf<BoxStream>, method: &'static str, outcome: Outcome) {
    let mut buf = Vec::new();
    let response = loop {
        match http::read_response(&buf) {
            Ok(Some((response, len))) => {
                buf.drain(..len);
                if (100..200).contains(&response.status) {
                    continue;
                }
                break response;
            }
            Ok(None) => {}
            Err(e) => return outcome.report(Err(format!("the collector's reply: {e}"))),
        }
        match fill(&mut r, &mut buf).await {
            Ok(true) => {}
            Ok(false) => {
                return outcome.report(Err(
                    "the collector closed the connection before it replied".into(),
                ));
            }
            Err(why) => return outcome.report(Err(why)),
        }
    };
    let framing = match http::response_framing(method, &response) {
        Ok(framing) => framing,
        Err(e) => return outcome.report(Err(format!("the collector's reply: {e}"))),
    };
    let (tx, body) = mpsc::channel(QUEUE);
    outcome.report(Ok(Response {
        status: response.status,
        fields: response.fields,
        body,
    }));
    if let Err(why) = read_body(&mut r, buf, framing, &tx).await {
        // The receiver may be gone; then nobody reads the body.
        let _ = tx.send(Err(why)).await;
    }
}

/// Streams a reply's body to `tx`, its transfer coding removed: `Ok` at its
/// end, or when nobody reads it any more.
async fn read_body(
    r: &mut ReadHalf<BoxStream>,
    mut buf: Vec<u8>,
    framing: Framing,
    tx: &mpsc::Sender<Result<Vec<u8>, String>>,
) -> Result<(), String> {
    let short = || "the collector's reply ended before its body did".to_owned();
    match framing {
        Framing::Empty => Ok(()),
        Framing::Length(mut left) => loop {
            let take = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            if take > 0 {
                left -= take as u64;
                let rest = buf.split_off(take);
                if tx.send(Ok(buf)).await.is_err() {
                    return Ok(());
                }
                buf = rest;
            }
            if left == 0 {
                return Ok(());
            }
            if !fill(r, &mut buf).await? {
                return Err(short());
            }
        },
        Framing::Chunked => {
            let mut decoder = Chunked::new();
            loop {
                let mut data = Vec::new();
                let progress = decoder
                    .decode(&buf, &mut data)
                    .map_err(|e| format!("the collector's reply: {e}"))?;
                buf.drain(..progress.consumed);
                if !data.is_empty() && tx.send(Ok(data)).await.is_err() {
                    return Ok(());
                }
                if progress.end.is_some() {
                    return Ok(());
                }
                if !fill(r, &mut buf).await? {
                    return Err(short());
                }
            }
        }
        Framing::UntilClose => loop {
            if !buf.is_empty() && tx.send(Ok(std::mem::take(&mut buf))).await.is_err() {
                return Ok(());
            }
            if !fill(r, &mut buf).await? {
                return Ok(());
            }
        },
    }
}

/// The collector, as the session reaches it.
#[derive(Clone)]
pub struct Client {
    transport: Arc<dyn Transport>,
    token: Option<String>,
    log: Arc<dyn Log>,
}

impl Client {
    /// A client over `transport`, sending `token` as a bearer token on
    /// every request when there is one (COLLOUT-9), and logging each
    /// failure to `log`.
    #[must_use]
    pub fn new(transport: Arc<dyn Transport>, token: Option<String>, log: Arc<dyn Log>) -> Self {
        Self {
            transport,
            token,
            log,
        }
    }

    /// The relay's log, which the client writes its failures to.
    #[must_use]
    pub fn log(&self) -> &Arc<dyn Log> {
        &self.log
    }

    /// Logs `result`'s failure.
    fn logged<T>(&self, result: Result<T, String>) -> Result<T, String> {
        if let Err(why) = &result {
            self.log.event(Level::Warn, &format!("collector: {why}"));
        }
        result
    }

    fn head(&self, method: &'static str, path: &str, body: Body) -> Head {
        let mut fields = Vec::new();
        if let Some(token) = &self.token {
            fields.push(("Authorization".to_owned(), format!("Bearer {token}")));
        }
        Head {
            method,
            path: path.to_owned(),
            fields,
            body,
        }
    }

    async fn whole(&self, mut head: Head, body: Option<(&str, Vec<u8>)>) -> Reply {
        let bytes = match body {
            None => Vec::new(),
            Some((content_type, bytes)) => {
                if !content_type.is_empty() {
                    head.fields
                        .push(("Content-Type".to_owned(), content_type.to_owned()));
                }
                head.body = Body::Length(bytes.len() as u64);
                bytes
            }
        };
        let mut exchange = self.transport.open(head).await?;
        if !bytes.is_empty() {
            exchange.send(bytes).await?;
        }
        exchange.finish(Vec::new()).await
    }

    /// Sends the signal `POST path`, with a JSON body when one is given, and
    /// waits [`SIGNAL_TIMEOUT`] for 200 or 204 (COLLIN-33).
    ///
    /// # Errors
    ///
    /// Why the signal was not delivered.
    pub async fn signal(&self, path: &str, json: Option<Vec<u8>>) -> Result<(), String> {
        let head = self.head("POST", path, Body::Empty);
        let body = json.map(|b| ("application/json", b));
        self.logged(
            match tokio::time::timeout(SIGNAL_TIMEOUT, self.whole(head, body)).await {
                Err(_) => Err(format!("{path}: no reply within 15 s")),
                Ok(Err(why)) => Err(format!("{path}: {why}")),
                Ok(Ok(r)) if matches!(r.status, 200 | 204) => Ok(()),
                Ok(Ok(r)) => Err(format!("{path}: the collector answered {}", r.status)),
            },
        )
    }

    /// Sends the output `method path` with `bytes` as its body, which has
    /// no `Content-Type` (COLLOUT-20) when `content_type` is empty; only 200
    /// is the output stored (COLLOUT-25).
    ///
    /// # Errors
    ///
    /// Why the output was not stored.
    pub async fn store(
        &self,
        method: &'static str,
        path: &str,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> Result<(), String> {
        let head = self.head(method, path, Body::Empty);
        self.logged(match self.whole(head, Some((content_type, bytes))).await {
            Err(why) => Err(format!("{path}: {why}")),
            Ok(r) if r.status == 200 => Ok(()),
            Ok(r) => Err(format!("{path}: the collector answered {}", r.status)),
        })
    }

    /// Fetches the input `GET path`, its reply head within
    /// [`INPUT_TIMEOUT`]; only a 200 is the input (COLLIN-28).
    ///
    /// # Errors
    ///
    /// Why there is no input: another status, or a failure.
    pub async fn fetch(&self, path: &str) -> Result<Response, String> {
        let head = self.head("GET", path, Body::Empty);
        match tokio::time::timeout(INPUT_TIMEOUT, self.whole(head, None)).await {
            Err(_) => self.logged(Err(format!("{path}: no reply within 5 minutes"))),
            Ok(Err(why)) => self.logged(Err(format!("{path}: {why}"))),
            Ok(Ok(r)) if r.status == 200 => Ok(r),
            // The input's absence.
            Ok(Ok(r)) if r.status == 404 => Err(format!("{path}: the collector answered 404")),
            Ok(Ok(r)) => self.logged(Err(format!("{path}: the collector answered {}", r.status))),
        }
    }

    /// Opens the streamed upload `PUT path`: the ledger, an artifact, or,
    /// with `hashed`, a capture, whose body's BLAKE2b-256 goes in the
    /// declared trailer `Warden-Hash` (COLLOUT-18).
    ///
    /// # Errors
    ///
    /// Why the request could not be opened.
    pub async fn upload(&self, path: &str, hashed: bool) -> Result<Upload, String> {
        self.stream("PUT", path, None, hashed).await
    }

    /// Opens the streamed request `method path`, with its `Content-Type`
    /// when one is given: the console's `POST /v1/output` (COLLOUT-21),
    /// whose body goes as the build sends it.
    ///
    /// # Errors
    ///
    /// Why the request could not be opened.
    pub async fn stream(
        &self,
        method: &'static str,
        path: &str,
        content_type: Option<&str>,
        hashed: bool,
    ) -> Result<Upload, String> {
        let mut head = self.head(method, path, Body::Streamed);
        if let Some(content_type) = content_type {
            head.fields
                .push(("Content-Type".to_owned(), content_type.to_owned()));
        }
        if hashed {
            head.fields
                .push(("Trailer".to_owned(), "Warden-Hash".to_owned()));
        }
        let exchange = self.logged(
            self.transport
                .open(head)
                .await
                .map_err(|why| format!("{path}: {why}")),
        )?;
        Ok(Upload {
            exchange,
            hasher: hashed.then(Blake2b256::new),
            path: path.to_owned(),
            log: Some(Arc::clone(&self.log)),
        })
    }
}

/// A streamed upload in progress. Its first failure is logged.
pub struct Upload {
    exchange: Exchange,
    hasher: Option<Blake2b256>,
    path: String,
    /// The log, until a failure has been written to it.
    log: Option<Arc<dyn Log>>,
}

impl Upload {
    /// Logs `why`, the upload's failure, unless one has been logged.
    fn failed(&mut self, why: String) -> String {
        if let Some(log) = self.log.take() {
            log.event(Level::Warn, &format!("collector: {why}"));
        }
        why
    }

    /// Sends a piece of the body.
    ///
    /// # Errors
    ///
    /// The upload has failed or been answered.
    pub async fn send(&mut self, data: Vec<u8>) -> Result<(), String> {
        if let Some(hasher) = &mut self.hasher {
            hasher.update(&data);
        }
        match self.exchange.send(data).await {
            Ok(()) => Ok(()),
            Err(why) => Err(self.failed(format!("{}: {why}", self.path))),
        }
    }

    /// Ready, with why, once the upload has failed or been answered before
    /// its body ended.
    pub fn poll_failure(&mut self, cx: &mut Context<'_>) -> Poll<String> {
        match self.exchange.poll_reply(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(why) => {
                let why = format!("{}: {why}", self.path);
                Poll::Ready(self.failed(why))
            }
        }
    }

    /// Ends the body, with its `Warden-Hash` trailer when hashed, and waits
    /// for the reply: only 200 is the output stored (COLLOUT-25).
    ///
    /// # Errors
    ///
    /// Why the output was not stored.
    pub async fn finish(mut self) -> Result<(), String> {
        let trailers = self.hasher.take().map_or_else(Vec::new, |h| {
            vec![("Warden-Hash".to_owned(), crate::hex::lower(&h.finalize()))]
        });
        let path = std::mem::take(&mut self.path);
        let log = self.log.take();
        let ended = match self.exchange.finish(trailers).await {
            Err(why) => Err(format!("{path}: {why}")),
            Ok(r) if r.status == 200 => Ok(()),
            Ok(r) => Err(format!("{path}: the collector answered {}", r.status)),
        };
        if let (Err(why), Some(log)) = (&ended, log) {
            log.event(Level::Warn, &format!("collector: {why}"));
        }
        ended
    }
}

pub mod tunnel;

#[cfg(test)]
mod tests;
