//! The proxy (GUEST-41 to GUEST-47, GUEST-49): one loop per build
//! connection, on port 80 and, after TLS, on 443, serving HTTP/1.0 and 1.1
//! in origin and absolute form.
//!
//! Each request for a host that is not reserved is proxied upstream and
//! recorded as Go records it: an open (`http-open`, with the absolute URL),
//! the request's head, its body, the response's head and its body, closed
//! with the status. Heads are the [`HeaderBlock`]s: the request's is the
//! bytes received (the intent), the response's exactly the bytes sent to
//! the build, a `Connection: close` the relay adds and its own `502`
//! included (N20). A body is hashed with its transfer coding removed and its
//! content coding kept; a chunked body's trailers are forwarded unchanged
//! and recorded as one more header checkpoint before what follows them
//! (O6). The request goes upstream unchanged but for its target, put in
//! origin form; no header is added (O10). Interim responses are neither
//! forwarded nor recorded (O7), a status outside 100 to 599 is a recorded
//! `502` (O9), and `CONNECT` and `Upgrade` are answered `400 not proxied:
//! CONNECT and Upgrade`, recorded with no upstream (O4).
//!
//! The [`Gates`] come first: after completion every recordable request gets
//! `503 build complete` (D18), and after the ledger's stream has failed
//! `503 ledger unavailable` (Decision 12), unrecorded, and the connection
//! closes. An exchange in flight when the stream fails is aborted where it
//! stands, and its build connection ends ([`Gates::recording`]). A record
//! that cannot be written aborts the exchange.
//!
//! A response's close is recorded before its last bytes are sent
//! ([`Exchange::end`]): the build can complete the moment it has them, and
//! the completion ends the ledger, which must hold how the exchange ended.

use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::Poll;
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::claim::Capture;
use crate::collector::Upload;
use crate::guest;
use crate::http::{self, Chunked, Field, Framing, HeaderBlock};
use crate::io::{BoxFuture, BoxStream, Through};
use crate::ledger::writer::{FailClosed, Writer};
use crate::ledger::{Channel, Hasher, Kind, Metadata, Payload};
use crate::log::Level;

/// How long the build has to send a request's head (O3).
pub const HEAD_TIME: Duration = Duration::from_secs(30);

/// How much is read at once.
const READ: usize = 64 << 10;

/// What refuses every recordable request: the build's completion (D18) and
/// the ledger stream's failure (Decision 12).
#[derive(Debug, Default)]
pub struct Gates {
    /// The fail-closed state the ledger's writer sets.
    pub failed: Arc<FailClosed>,
    completed: AtomicBool,
}

impl Gates {
    /// Gates over the ledger writer's fail-closed state.
    #[must_use]
    pub fn new(failed: Arc<FailClosed>) -> Arc<Self> {
        Arc::new(Self {
            failed,
            completed: AtomicBool::new(false),
        })
    }

    /// Marks the build complete: nothing more is recorded.
    pub fn complete(&self) {
        self.completed.store(true, Ordering::SeqCst);
    }

    /// Whether the build has completed.
    #[must_use]
    pub fn completed(&self) -> bool {
        self.completed.load(Ordering::SeqCst)
    }

    /// The body of the `503` a recordable request gets now, if any.
    #[must_use]
    pub fn refusal(&self) -> Option<&'static str> {
        if self.completed() {
            Some("build complete")
        } else if self.failed.cause().is_some() {
            Some("ledger unavailable")
        } else {
            None
        }
    }

    /// Runs `work`, an exchange the ledger records, unless the ledger's
    /// stream fails first: `work` is then dropped where it stands, which
    /// aborts the exchange and leaves nothing more of it to reach the build
    /// (Decision 12), and the answer is `None`.
    pub async fn recording<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        let mut work = pin!(work);
        let mut failed = pin!(self.failed.failed());
        poll_fn(|cx| {
            if let Poll::Ready(done) = work.as_mut().poll(cx) {
                return Poll::Ready(Some(done));
            }
            failed.as_mut().poll(cx).map(|()| None)
        })
        .await
    }
}

/// Opens connections upstream on the build's behalf: the name resolved
/// through the claim's resolvers, the egress rule applied (GUEST-45,
/// GUEST-46), and TLS under the claim's roots when asked for (GUEST-43).
pub trait Upstream: Send + Sync {
    /// A connection to `host`:`port`, over TLS with `host` as the server
    /// name when `tls` is set; the error is logged, and the build gets `502`.
    fn connect<'a>(
        &'a self,
        host: &'a str,
        port: u16,
        tls: bool,
    ) -> BoxFuture<'a, Result<BoxStream, String>>;
}

/// Told the moment each proxied request starts: the build's activity, which
/// the heartbeat reads (GUEST-20).
pub trait Activity: Send + Sync {
    /// The build did something now.
    fn touch(&self);
}

/// A reply of the relay's own: text, one line, with its length.
#[must_use]
pub fn reply(status: u16, line: &str, close: bool) -> Vec<u8> {
    let mut body = line.as_bytes().to_vec();
    body.push(b'\n');
    reply_bytes(status, TEXT, &body, close)
}

/// The `Content-Type` of the relay's text replies.
pub const TEXT: &str = "text/plain; charset=utf-8";

/// A reply of the relay's own: `body` exactly, with its type and length.
#[must_use]
pub fn reply_bytes(status: u16, content_type: &str, body: &[u8], close: bool) -> Vec<u8> {
    let mut out = head_bytes(status, content_type, body.len() as u64, close);
    out.extend_from_slice(body);
    out
}

/// A reply of the relay's own as sent to a `method` request: to a `HEAD`,
/// its head alone with its `Content-Length` kept, since a response to
/// `HEAD` has no content (RFC 9112, section 6.3) and a body would be read
/// as the start of the next response on a kept connection.
#[must_use]
pub fn answering(method: &str, mut reply: Vec<u8>) -> Vec<u8> {
    if method == "HEAD"
        && let Some(end) = reply.windows(4).position(|w| w == b"\r\n\r\n")
    {
        reply.truncate(end + 4);
    }
    reply
}

/// The head of a reply of the relay's own, for a body of `len` bytes.
#[must_use]
pub fn head_bytes(status: u16, content_type: &str, len: u64, close: bool) -> Vec<u8> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    };
    let mut out = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {len}\r\n"
    );
    if close {
        out.push_str("Connection: close\r\n");
    }
    out.push_str("\r\n");
    out.into_bytes()
}

/// A build connection: its stream, and bytes read past what was used.
pub struct Conn {
    pub(crate) stream: BoxStream,
    buf: Vec<u8>,
}

/// Why a head could not be read.
pub(crate) enum HeadError {
    Io,
    TooLarge,
    Malformed,
}

impl Conn {
    /// A connection over `stream`.
    #[must_use]
    pub fn new(stream: BoxStream) -> Self {
        Self {
            stream,
            buf: Vec::new(),
        }
    }

    /// Reads more: false at the stream's end.
    async fn fill(&mut self) -> std::io::Result<bool> {
        let mut chunk = vec![0; READ];
        let n = self.stream.read(&mut chunk).await?;
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(n > 0)
    }

    /// The next request's head: `None` at a clean end.
    pub(crate) async fn request(&mut self) -> Result<Option<http::Request>, HeadError> {
        loop {
            match http::read_request(&self.buf) {
                Ok(Some((request, len))) => {
                    self.buf.drain(..len);
                    return Ok(Some(request));
                }
                Ok(None) => {}
                Err(http::Error::TooLarge) => return Err(HeadError::TooLarge),
                Err(_) => return Err(HeadError::Malformed),
            }
            match self.fill().await {
                Ok(true) => {}
                Ok(false) if self.buf.is_empty() => return Ok(None),
                Ok(false) | Err(_) => return Err(HeadError::Io),
            }
        }
    }
}

/// A request body read in pieces, its transfer coding removed.
pub(crate) struct BodyReader {
    framing: Framing,
    left: u64,
    decoder: Chunked,
    ended: bool,
}

impl BodyReader {
    pub(crate) fn new(framing: Framing) -> Self {
        let left = match framing {
            Framing::Length(n) => n,
            _ => 0,
        };
        Self {
            framing,
            left,
            decoder: Chunked::new(),
            ended: matches!(framing, Framing::Empty),
        }
    }

    /// The body's next piece: `None` at its end, `Err` when the build's
    /// stream failed or ended first, or the body is malformed.
    pub(crate) async fn next(&mut self, conn: &mut Conn) -> Result<Option<Vec<u8>>, ()> {
        loop {
            if self.ended {
                return Ok(None);
            }
            match self.framing {
                Framing::Length(_) if !conn.buf.is_empty() => {
                    let take = conn
                        .buf
                        .len()
                        .min(usize::try_from(self.left).unwrap_or(usize::MAX));
                    let piece: Vec<u8> = conn.buf.drain(..take).collect();
                    self.left -= take as u64;
                    self.ended = self.left == 0;
                    return Ok(Some(piece));
                }
                Framing::Chunked if !conn.buf.is_empty() => {
                    let mut data = Vec::new();
                    let progress = self.decoder.decode(&conn.buf, &mut data).map_err(|_| ())?;
                    conn.buf.drain(..progress.consumed);
                    self.ended = progress.end.is_some();
                    if !data.is_empty() {
                        return Ok(Some(data));
                    }
                    if self.ended || progress.consumed > 0 {
                        continue;
                    }
                }
                _ => {}
            }
            if !conn.fill().await.map_err(|_| ())? {
                return Err(());
            }
        }
    }

    /// Reads the rest of the body, dropping it.
    pub(crate) async fn drain(&mut self, conn: &mut Conn) -> Result<(), ()> {
        while self.next(conn).await?.is_some() {}
        Ok(())
    }
}

/// Where a request goes upstream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// Over TLS.
    pub tls: bool,
    /// The host it goes to (an IPv6 address in brackets): the request's,
    /// or inside TLS the server name (GUEST-43).
    pub host: String,
    /// The host that decides whether the request is a reserved host's
    /// (GUEST-17): the request's, inside TLS too.
    pub routed: String,
    /// For a target in absolute form, the authority the upstream request's
    /// `Host` carries in place of the build's (RFC 9112, section 3.2.2).
    pub authority: Option<String>,
    /// The port.
    pub port: u16,
    /// The target in origin form.
    pub path: String,
    /// The absolute URL the ledger records.
    pub url: String,
}

/// Splits `host[:port]`, an IPv6 address in brackets.
fn host_port(authority: &str, default: u16) -> Option<(String, u16)> {
    let (host, port) = if authority.starts_with('[') {
        let end = authority.find(']')?;
        let (host, rest) = authority.split_at(end + 1);
        (host, rest.strip_prefix(':'))
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    let port = match port {
        None | Some("") => default,
        Some(p) => p.parse().ok().filter(|p| *p != 0)?,
    };
    (!host.is_empty()).then(|| (host.to_owned(), port))
}

/// Where `request` goes: its absolute URL, or its `Host`, or, inside TLS,
/// the server name the client sent (GUEST-41, GUEST-43).
///
/// # Errors
///
/// Why the request names no host the relay can proxy to.
pub fn target(request: &http::Request, sni: Option<&str>) -> Result<Target, String> {
    let t = &request.target;
    if request.method == "CONNECT" {
        // Authority form, refused before any upstream (O4); recorded as
        // written.
        let (host, port) =
            host_port(t, 443).ok_or_else(|| format!("{t} is not in authority form"))?;
        return Ok(Target {
            tls: false,
            routed: host.clone(),
            host,
            port,
            path: String::new(),
            url: t.clone(),
            authority: None,
        });
    }
    let scheme = t.find("://").map(|at| t[..at].to_ascii_lowercase());
    if let Some(scheme) = scheme.filter(|s| s == "http" || s == "https") {
        let rest = &t[scheme.len() + 3..];
        let (authority, path) = rest.find('/').map_or((rest, "/"), |at| rest.split_at(at));
        let tls = scheme == "https";
        let (host, port) = host_port(authority, if tls { 443 } else { 80 })
            .ok_or_else(|| format!("{t} names no host"))?;
        return Ok(Target {
            tls,
            routed: host.clone(),
            host,
            port,
            path: path.to_owned(),
            url: t.clone(),
            authority: Some(authority.to_owned()),
        });
    }
    if !t.starts_with('/') {
        return Err(format!("{t} is not in origin or absolute form"));
    }
    let host_field = http::values(&request.fields, "host")
        .next()
        .and_then(|v| std::str::from_utf8(v).ok())
        .map(str::trim)
        .unwrap_or_default();
    if let Some(sni) = sni {
        // Inside TLS the request decides whether it is a reserved host's,
        // by its Host or else the server name (GUEST-17); anything else goes
        // to the server name on port 443 with its Host unchanged (GUEST-43),
        // and the record names the server name (http-open).
        let authority = if host_field.is_empty() {
            sni
        } else {
            host_field
        };
        let (routed, _) =
            host_port(authority, 443).ok_or_else(|| "the request names no host".to_owned())?;
        return Ok(Target {
            tls: true,
            host: sni.to_owned(),
            routed,
            port: 443,
            path: t.clone(),
            url: format!("https://{sni}{t}"),
            authority: None,
        });
    }
    let (host, port) =
        host_port(host_field, 80).ok_or_else(|| "the request names no host".to_owned())?;
    Ok(Target {
        tls: false,
        url: format!("http://{host_field}{t}"),
        routed: host.clone(),
        host,
        port,
        path: t.clone(),
        authority: None,
    })
}

/// The fields of a response head the relay composed or changed.
fn response_fields(block: &HeaderBlock) -> Vec<Field> {
    http::read_response(block.as_bytes())
        .ok()
        .flatten()
        .map(|(r, _)| r.fields)
        .unwrap_or_default()
}

/// A head with `Connection: close` added before its end.
fn with_close(block: &HeaderBlock) -> HeaderBlock {
    let bytes = block.as_bytes();
    let mut out = bytes[..bytes.len().saturating_sub(2)].to_vec();
    out.extend_from_slice(b"Connection: close\r\n\r\n");
    HeaderBlock::from_bytes(out)
}

/// The request as it goes upstream: its head with the target in origin
/// form, the rest of its bytes unchanged but, for a target in absolute
/// form, its `Host` fields, replaced by one that names `authority`.
fn upstream_head(request: &http::Request, path: &str, authority: Option<&str>) -> Vec<u8> {
    let bytes = request.block.as_bytes();
    let line_end = bytes.windows(2).position(|w| w == b"\r\n").unwrap_or(0);
    let mut out = format!("{} {path} HTTP/1.{}", request.method, request.minor).into_bytes();
    let Some(authority) = authority else {
        out.extend_from_slice(&bytes[line_end..]);
        return out;
    };
    out.extend_from_slice(format!("\r\nHost: {authority}").as_bytes());
    // Each field line after the request line, its CRLF before it.
    let fields = &bytes[line_end..bytes.len().saturating_sub(2)];
    for line in fields.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let name = line.split(|&b| b == b':').next().unwrap_or_default();
        if line.is_empty() || name.eq_ignore_ascii_case(b"host") {
            continue;
        }
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(line);
    }
    out.extend_from_slice(b"\r\n\r\n");
    out
}

/// Whether a kept upstream connection is still idle: nothing is waiting to
/// be read on it. An origin that closed it while it was kept (its
/// keep-alive timeout) has left its end there, which a write would not
/// show, and bytes no request asked for make it unusable too.
async fn idle(stream: &mut BoxStream) -> bool {
    let mut byte = [0; 1];
    let mut buf = tokio::io::ReadBuf::new(&mut byte);
    poll_fn(|cx| {
        let read = std::pin::Pin::new(&mut **stream).poll_read(cx, &mut buf);
        Poll::Ready(read.is_pending())
    })
    .await
}

/// What went wrong while a body moved.
enum Moved {
    /// The side the body came from failed or ended early.
    From,
    /// The side it went to failed.
    To,
}

/// What a body's bytes, its transfer coding removed, go to besides the
/// other side: the ledger's hasher, and its capture when there is one. A
/// capture that fails is dropped: captures are not the ledger.
struct Seen {
    hashed: Hasher,
    capture: Option<Upload>,
}

impl Seen {
    fn new(capture: Option<Upload>) -> Self {
        Self {
            hashed: Hasher::new(),
            capture,
        }
    }

    async fn update(&mut self, data: &[u8]) {
        self.hashed.update(data);
        if let Some(capture) = &mut self.capture
            && !data.is_empty()
            && capture.send(data.to_vec()).await.is_err()
        {
            self.capture = None;
        }
    }

    /// The hasher; the capture ends on its own.
    fn finish(self) -> Hasher {
        if let Some(capture) = self.capture {
            tokio::spawn(async move {
                let _ = capture.finish().await;
            });
        }
        self.hashed
    }
}

/// A body's end, which [`move_body`] has read but not sent.
struct End {
    /// The bytes that complete the body, a chunked one's from its last
    /// chunk on at least: none when it has none, or when the connection's
    /// close is what ends it.
    last: Vec<u8>,
    /// The trailer block, if any; its bytes are in `last` too.
    trailers: Option<HeaderBlock>,
}

/// Moves one body of `framing` from `from` (whose extra bytes are in
/// `buf`) to `to`, unchanged, and gives `hashed` its bytes with their
/// transfer coding removed: all but the bytes that complete it, which the
/// caller sends, a response's once its close is recorded
/// ([`Exchange::end`]).
async fn move_body(
    from: &mut BoxStream,
    buf: &mut Vec<u8>,
    to: &mut BoxStream,
    framing: Framing,
    hashed: &mut Seen,
) -> Result<End, Moved> {
    let mut chunk = vec![0; READ];
    let mut more = async |from: &mut BoxStream, buf: &mut Vec<u8>| -> Result<(), Moved> {
        let n = from.read(&mut chunk).await.map_err(|_| Moved::From)?;
        if n == 0 {
            return Err(Moved::From);
        }
        buf.extend_from_slice(&chunk[..n]);
        Ok(())
    };
    match framing {
        Framing::Empty => Ok(End {
            last: Vec::new(),
            trailers: None,
        }),
        Framing::Length(mut left) => loop {
            let take = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            let piece: Vec<u8> = buf.drain(..take).collect();
            hashed.update(&piece).await;
            left -= take as u64;
            if left == 0 {
                return Ok(End {
                    last: piece,
                    trailers: None,
                });
            }
            to.write_all(&piece).await.map_err(|_| Moved::To)?;
            more(from, buf).await?;
        },
        Framing::Chunked => {
            let mut decoder = Chunked::new();
            loop {
                let mut data = Vec::new();
                let progress = decoder.decode(buf, &mut data).map_err(|_| Moved::From)?;
                hashed.update(&data).await;
                let piece: Vec<u8> = buf.drain(..progress.consumed).collect();
                if let Some(trailers) = progress.end {
                    return Ok(End {
                        last: piece,
                        trailers,
                    });
                }
                to.write_all(&piece).await.map_err(|_| Moved::To)?;
                more(from, buf).await?;
            }
        }
        Framing::UntilClose => loop {
            if !buf.is_empty() {
                hashed.update(buf).await;
                to.write_all(buf).await.map_err(|_| Moved::To)?;
                buf.clear();
            }
            let n = from.read(&mut chunk).await.map_err(|_| Moved::From)?;
            if n == 0 {
                return Ok(End {
                    last: Vec::new(),
                    trailers: None,
                });
            }
            buf.extend_from_slice(&chunk[..n]);
        },
    }
}

/// The proxy of one relay.
pub struct Proxy {
    writer: Writer,
    gates: Arc<Gates>,
    upstream: Arc<dyn Upstream>,
    activity: Arc<dyn Activity>,
    guest: Guest,
    capture: Capture,
    seq: AtomicU64,
}

/// An exchange's record, once opened.
struct Exchange<'a> {
    writer: &'a Writer,
    channel: Channel,
}

impl Exchange<'_> {
    async fn head(
        &self,
        block: &HeaderBlock,
        fields: &[Field],
        inbound: bool,
    ) -> Result<(), String> {
        let mut hasher = Hasher::new();
        hasher.update(block.as_bytes());
        let payload = if inbound {
            Payload::inbound(hasher)
        } else {
            Payload::outbound(hasher)
        };
        let meta = Metadata::http_headers_of(fields);
        self.writer
            .record(Kind::Checkpoint, &self.channel, payload, Some(meta))
            .await
    }

    async fn trailers(&self, block: Option<&HeaderBlock>, inbound: bool) -> Result<(), String> {
        match block {
            None => Ok(()),
            Some(block) => {
                self.head(block, &http::trailer_fields(block), inbound)
                    .await
            }
        }
    }

    async fn request_body(&self, hashed: Hasher) -> Result<(), String> {
        let meta = Metadata::http_body(None);
        self.writer
            .record(
                Kind::Checkpoint,
                &self.channel,
                Payload::outbound(hashed),
                Some(meta),
            )
            .await
    }

    async fn close(&self, hashed: Hasher, status: u16) -> Result<(), String> {
        let meta = Metadata::http_body(Some(status));
        self.writer
            .record(
                Kind::Close,
                &self.channel,
                Payload::inbound(hashed),
                Some(meta),
            )
            .await
    }

    /// Ends a recorded response, the one way one ends whole: records its
    /// close, then sends `last`, the bytes that complete it, and says
    /// whether they were sent. In that order a build that has the whole
    /// response is one whose ledger has its close, and one whose close
    /// cannot be recorded does not get the whole response. If `last` is then
    /// not delivered, the ledger says more than the build received, never
    /// less. A response until close has no `last`: its end is the
    /// connection's, which comes after this either way.
    async fn end(
        &self,
        conn: &mut Conn,
        hashed: Hasher,
        status: u16,
        last: &[u8],
    ) -> Result<bool, String> {
        self.close(hashed, status).await?;
        Ok(conn.stream.write_all(last).await.is_ok())
    }
}

/// Whether the connection stays open after an exchange.
type Keep = bool;

/// An upstream connection kept for the next request of the same build
/// connection, while host, port and TLS stay the same.
struct Held {
    host: String,
    port: u16,
    tls: bool,
    stream: BoxStream,
}

/// What the upstream's response did: whether the build connection stays
/// open, and the upstream connection when it can serve the next request.
type Responded = (Keep, Option<BoxStream>);

impl Proxy {
    /// A proxy recording through `writer`, refusing by `gates`, connecting
    /// through `upstream`, telling `activity` of each request, serving
    /// the reserved hosts with `guest`, and capturing what `capture` says
    /// (CLAIM-25).
    #[must_use]
    pub fn new(
        writer: Writer,
        gates: Arc<Gates>,
        upstream: Arc<dyn Upstream>,
        activity: Arc<dyn Activity>,
        guest: Guest,
        capture: Capture,
    ) -> Self {
        Self {
            writer,
            gates,
            upstream,
            activity,
            guest,
            capture,
            seq: AtomicU64::new(0),
        }
    }

    /// Serves one build connection to its end; `sni` is the server name of
    /// a connection that arrived over TLS on port 443. Each reply is
    /// flushed before the next request is read or the connection is let
    /// go: a TLS stream holds what the connection could not take yet.
    pub async fn serve(&self, conn: &mut Conn, sni: Option<&str>) {
        let mut kept = None;
        loop {
            let keep = match tokio::time::timeout(HEAD_TIME, conn.request()).await {
                Err(_) | Ok(Ok(None) | Err(HeadError::Io)) => return,
                Ok(Err(HeadError::TooLarge)) => {
                    let _ = conn
                        .stream
                        .write_all(&reply(431, "request header too large", true))
                        .await;
                    false
                }
                Ok(Err(HeadError::Malformed)) => {
                    let _ = conn
                        .stream
                        .write_all(&reply(400, "malformed request", true))
                        .await;
                    false
                }
                Ok(Ok(Some(request))) => self.exchange(conn, &request, sni, &mut kept).await,
            };
            if conn.stream.flush().await.is_err() || !keep {
                return;
            }
        }
    }

    /// Serves one connection to port 443: the TLS handshake under the
    /// interceptor's `config` within 10 s, then its requests, the server
    /// name the client sent naming them in the record. A handshake the
    /// configuration refuses (no server name, or past the CA's not-after)
    /// ends the connection with the alert rustls sends.
    pub async fn serve_intercepted(&self, stream: BoxStream, config: Arc<rustls::ServerConfig>) {
        let accept = tokio_rustls::TlsAcceptor::from(config).accept(stream);
        let Ok(Ok(tls)) = tokio::time::timeout(crate::upstream::HANDSHAKE_TIME, accept).await
        else {
            return;
        };
        let Some(sni) = tls.get_ref().1.server_name().map(str::to_owned) else {
            return;
        };
        let mut conn = Conn::new(Box::new(Through::new(tls)));
        self.serve(&mut conn, Some(&sni)).await;
    }

    /// Answers one request: whether the connection stays open.
    async fn exchange(
        &self,
        conn: &mut Conn,
        request: &http::Request,
        sni: Option<&str>,
        kept: &mut Option<Held>,
    ) -> Keep {
        let Ok(target) = target(request, sni) else {
            let _ = conn
                .stream
                .write_all(&answering(
                    &request.method,
                    reply(400, "the request names no host", true),
                ))
                .await;
            return false;
        };
        // A request for `artifacts` or `cwd` is the guest API's, whatever
        // its method, and never proxied (GUEST-17, D10).
        if let Some(host) = guest::reserved(&target.routed) {
            return self.reserved(conn, request, &target, host).await;
        }
        if let Some(why) = self.gates.refusal() {
            let refused = answering(&request.method, reply(503, why, true));
            let _ = conn.stream.write_all(&refused).await;
            return false;
        }
        self.activity.touch();
        let proxied = self.proxy(conn, request, &target, kept);
        matches!(self.gates.recording(proxied).await, Some(Ok(true)))
    }

    /// Opens the exchange's record: the open and the request's head.
    async fn open(&self, request: &http::Request, url: &str) -> Result<Exchange<'_>, String> {
        let protocol = format!("HTTP/1.{}", request.minor);
        let meta = Metadata::http_open(&request.method, url, &protocol);
        let channel = self.writer.open(Some(meta)).await?;
        let exchange = Exchange {
            writer: &self.writer,
            channel,
        };
        exchange
            .head(&request.block, &request.fields, false)
            .await?;
        Ok(exchange)
    }

    /// Answers a `method` request with the relay's own reply, recorded as
    /// the response: to a `HEAD`, with no body.
    async fn own_reply(
        conn: &mut Conn,
        exchange: &Exchange<'_>,
        method: &str,
        status: u16,
        body: &str,
        close: bool,
    ) -> Result<Keep, String> {
        let full = reply(status, body, close);
        let split = full.len() - body.len() - 1;
        let bytes = answering(method, full);
        let block = HeaderBlock::from_bytes(bytes[..split].to_vec());
        exchange
            .head(&block, &response_fields(&block), true)
            .await?;
        let mut hashed = Hasher::new();
        hashed.update(&bytes[split..]);
        let sent = exchange.end(conn, hashed, status, &bytes).await?;
        Ok(sent && !close)
    }

    /// An upstream connection for `target` with the request's head written
    /// to it: the one kept, if it is for the same place, still open and
    /// takes the head, else a new one.
    async fn upstream_for(
        &self,
        target: &Target,
        head: &[u8],
        kept: &mut Option<Held>,
    ) -> Result<BoxStream, String> {
        if let Some(h) = kept.take()
            && h.host == target.host
            && h.port == target.port
            && h.tls == target.tls
        {
            let mut stream = h.stream;
            if idle(&mut stream).await && stream.write_all(head).await.is_ok() {
                return Ok(stream);
            }
        }
        let mut stream = self
            .upstream
            .connect(&target.host, target.port, target.tls)
            .await?;
        stream
            .write_all(head)
            .await
            .map_err(|e| format!("sending the request: {e}"))?;
        Ok(stream)
    }

    /// Logs the relay's `502` for `url` and its cause.
    fn unreachable(&self, url: &str, cause: &str) {
        self.guest
            .client
            .log()
            .event(Level::Warn, &format!("502 for {url}: {cause}"));
    }

    fn captures_headers(&self) -> bool {
        matches!(self.capture, Capture::Headers | Capture::All)
    }

    fn captures_bodies(&self) -> bool {
        matches!(self.capture, Capture::Bodies | Capture::All)
    }

    /// Opens a capture's upload (COLLOUT-15): `None` when it fails, which
    /// is not the build's failure.
    async fn capture(&self, name: &str) -> Option<Upload> {
        let path = format!("/v1/captures/{name}");
        self.guest.client.upload(&path, true).await.ok()
    }

    /// Captures a head's bytes, on its own.
    fn capture_block(&self, name: String, block: &HeaderBlock) {
        let client = self.guest.client.clone();
        let bytes = block.as_bytes().to_vec();
        tokio::spawn(async move {
            if let Ok(mut upload) = client.upload(&format!("/v1/captures/{name}"), true).await
                && upload.send(bytes).await.is_ok()
            {
                let _ = upload.finish().await;
            }
        });
    }

    /// Proxies one request, recording it: `Err` when a record could not be
    /// written, which ends the connection.
    async fn proxy(
        &self,
        conn: &mut Conn,
        request: &http::Request,
        target: &Target,
        kept: &mut Option<Held>,
    ) -> Result<Keep, String> {
        let exchange = self.open(request, &target.url).await?;
        // The capture names (N15): a sequence, the method, host and path.
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let path = target.path.split('?').next().unwrap_or_default();
        let name =
            |suffix: &str| guest::capture_name(seq, &request.method, &target.host, path, suffix);
        if self.captures_headers() {
            self.capture_block(name("request-headers"), &request.block);
        }
        let refused = request.method == "CONNECT"
            || http::values(&request.fields, "upgrade").next().is_some();
        let framing = match http::request_framing(request) {
            Ok(framing) if !refused => framing,
            _ => {
                let why = if refused {
                    "not proxied: CONNECT and Upgrade"
                } else {
                    "malformed request"
                };
                return Self::own_reply(conn, &exchange, &request.method, 400, why, true).await;
            }
        };
        let unreachable = "upstream unreachable";
        let head = upstream_head(request, &target.path, target.authority.as_deref());
        let mut up = match self.upstream_for(target, &head, kept).await {
            Ok(up) => up,
            Err(cause) => {
                self.unreachable(&target.url, &cause);
                // A body the build has not sent leaves the connection unusable.
                let close = framing != Framing::Empty;
                return Self::own_reply(conn, &exchange, &request.method, 502, unreachable, close)
                    .await;
            }
        };
        let continues = http::list(&request.fields, "expect")
            .iter()
            .any(|e| e.eq_ignore_ascii_case(b"100-continue"));
        if framing != Framing::Empty
            && continues
            && request.minor >= 1
            && conn
                .stream
                .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                .await
                .is_err()
        {
            return Ok(false);
        }
        let capture = if self.captures_bodies() && framing != Framing::Empty {
            self.capture(&name("request-body")).await
        } else {
            None
        };
        let mut seen = Seen::new(capture);
        let moved = move_body(&mut conn.stream, &mut conn.buf, &mut up, framing, &mut seen).await;
        let hashed = seen.finish();
        // A request's last bytes wait for no record: the upstream completes
        // no build.
        let moved = match moved {
            Ok(end) => up
                .write_all(&end.last)
                .await
                .map(|()| end.trailers)
                .map_err(|_| Moved::To),
            Err(why) => Err(why),
        };
        let trailers = match moved {
            Ok(trailers) => trailers,
            Err(Moved::From) => return Ok(false),
            Err(Moved::To) => {
                self.unreachable(
                    &target.url,
                    "the upstream connection failed during the request body",
                );
                return Self::own_reply(conn, &exchange, &request.method, 502, unreachable, true)
                    .await;
            }
        };
        if framing != Framing::Empty {
            exchange.request_body(hashed).await?;
            exchange.trailers(trailers.as_ref(), false).await?;
        }
        let (keep, reusable) = self
            .respond(
                conn,
                request,
                (&exchange, &target.url),
                up,
                [name(""), name("response-headers")],
            )
            .await?;
        *kept = reusable.map(|stream| Held {
            host: target.host.clone(),
            port: target.port,
            tls: target.tls,
            stream,
        });
        Ok(keep)
    }

    /// Reads the upstream's response and sends it to the build, recording
    /// it in `exchange`, the request for `url`.
    async fn respond(
        &self,
        conn: &mut Conn,
        request: &http::Request,
        (exchange, url): (&Exchange<'_>, &str),
        mut up: BoxStream,
        [body_name, headers_name]: [String; 2],
    ) -> Result<Responded, String> {
        let unreachable = "upstream unreachable";
        let mut buf = Vec::new();
        let mut cause = "the upstream sent no response".to_owned();
        let response = loop {
            match http::read_response(&buf) {
                // Interim responses are neither forwarded nor recorded (O7).
                Ok(Some((response, len))) if (100..200).contains(&response.status) => {
                    buf.drain(..len);
                    continue;
                }
                Ok(Some((response, len))) => {
                    buf.drain(..len);
                    break Some(response);
                }
                Ok(None) => {}
                Err(e) => {
                    cause = format!("the upstream's response head: {e}");
                    break None;
                }
            }
            let mut chunk = vec![0; READ];
            match up.read(&mut chunk).await {
                Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                Ok(_) => break None,
                Err(e) => {
                    cause = format!("reading the upstream's response: {e}");
                    break None;
                }
            }
        };
        let framing = match &response {
            None => Err(cause),
            Some(r) if !(200..=599).contains(&r.status) => Err(format!(
                "the upstream's status {} is out of range",
                r.status
            )),
            Some(r) => http::response_framing(&request.method, r)
                .map_err(|e| format!("the upstream's response framing: {e}")),
        };
        let (Some(response), Ok(framing)) = (response, framing.as_ref().map(|f| *f)) else {
            self.unreachable(url, framing.err().as_deref().unwrap_or_default());
            let keep =
                Self::own_reply(conn, exchange, &request.method, 502, unreachable, false).await?;
            return Ok((keep, None));
        };
        let keep = http::keep_alive(request, &response.fields) && framing != Framing::UntilClose;
        let (block, fields) = if keep || http::connection_has(&response.fields, "close") {
            (response.block, response.fields)
        } else {
            let block = with_close(&response.block);
            let fields = response_fields(&block);
            (block, fields)
        };
        exchange.head(&block, &fields, true).await?;
        if self.captures_headers() {
            self.capture_block(headers_name, &block);
        }
        let (hashed, last) = if framing == Framing::Empty {
            // With no body the head is what completes the response.
            (Hasher::new(), block.as_bytes().to_vec())
        } else {
            if conn.stream.write_all(block.as_bytes()).await.is_err() {
                exchange.close(Hasher::new(), response.status).await?;
                return Ok((false, None));
            }
            let capture = if self.captures_bodies() {
                self.capture(&body_name).await
            } else {
                None
            };
            let mut seen = Seen::new(capture);
            let moved = move_body(&mut up, &mut buf, &mut conn.stream, framing, &mut seen).await;
            let hashed = seen.finish();
            let Ok(end) = moved else {
                exchange.close(hashed, response.status).await?;
                return Ok((false, None));
            };
            exchange.trailers(end.trailers.as_ref(), true).await?;
            (hashed, end.last)
        };
        let sent = exchange.end(conn, hashed, response.status, &last).await?;
        let reusable = (keep && sent && buf.is_empty()).then_some(up);
        Ok((keep && sent, reusable))
    }
}

mod reserved;
pub use reserved::{Complete, Guest, MAX_ARTIFACT};

#[cfg(test)]
mod tests;
