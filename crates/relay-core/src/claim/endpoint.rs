//! The claim endpoint (`relay-claim`, CLAIM-1 to CLAIM-16, CLAIM-42 to
//! CLAIM-51): `POST /v1/tunnel` and `POST /v1/claim` over the streams a
//! [`Listener`] accepts, one request a connection.
//!
//! A request is looked at in CLAIM-42's order: its path, its method (405),
//! its token (401, `Bearer` and one space exactly, compared in constant
//! time: D8), whether a tunnel or a claim is taken (409), then its body. The
//! tunnel needs `Connection: Upgrade` and `Upgrade: warden-tunnel` (D7); its
//! `101` is followed by HTTP/2 with the relay as the client, the bytes read
//! past the request's head handed to it first. A claim's request, head and
//! body, has [`CLAIM_TIME`] (N9) and its body [`MAX_BODY`]; it is read by
//! [`super::read`], then started by the [`Starter`]. A `400` leaves the
//! relay claimable (CLAIM-48), a `500` spends it (CLAIM-50), and a `200`
//! ends the endpoint (CLAIM-47): [`Endpoint::serve`] then returns.

use std::future::poll_fn;
use std::io;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::{Mutex, watch};
use tokio::time::Instant;

use super::{Claim, MAX_BODY, Mode, Refusal};
use crate::collector::tunnel::Tunnel;
use crate::http::{self, Chunked, Framing};
use crate::io::{BoxFuture, BoxStream, Listener};
use crate::log::{Level, Log};

/// How long a request to the endpoint has, head and body (N9).
pub const CLAIM_TIME: Duration = Duration::from_secs(30);

/// Starts the relay with a claim that has been read: the identity reply's
/// JSON body (CLAIM-33), or the refusal. A `400` refusal must come before
/// anything has changed (N11).
pub trait Starter: Send + Sync {
    /// Starts the relay with `claim`, on `tunnel` when one is open.
    fn start(
        &self,
        claim: Claim,
        tunnel: Option<Arc<Tunnel>>,
    ) -> BoxFuture<'_, Result<Vec<u8>, Refusal>>;
}

/// How the endpoint ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
    /// A claim was answered `200`.
    Claimed,
    /// A claim was answered `500 relay start failed: `: the relay is spent.
    Spent(String),
}

#[derive(Default)]
struct State {
    tunnel_taken: bool,
    tunnel: Option<Arc<Tunnel>>,
    processing: bool,
    done: bool,
}

/// The claim endpoint of a relay in one mode.
pub struct Endpoint {
    mode: Mode,
    token: String,
    state: Mutex<State>,
    ended: watch::Sender<Option<Ended>>,
    log: Arc<dyn Log>,
}

/// A reply: its status line's code and reason, its type and body.
fn reply(status: u16, body: &str) -> Vec<u8> {
    let reason = match status {
        101 => "Switching Protocols",
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        _ => "Internal Server Error",
    };
    let (kind, body) = if status == 200 {
        ("application/json", body.to_owned())
    } else {
        ("text/plain; charset=utf-8", format!("{body}\n"))
    };
    let mut out = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body.as_bytes());
    out
}

/// Whether `a` and `b` are equal, in time that depends on their lengths
/// alone (CLAIM-6).
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

enum Head {
    Request(http::Request, Vec<u8>),
    Closed,
    Malformed(String),
}

async fn read_head(stream: &mut BoxStream) -> io::Result<Head> {
    let mut buf = Vec::new();
    loop {
        match http::read_request(&buf) {
            Ok(Some((request, len))) => return Ok(Head::Request(request, buf.split_off(len))),
            Ok(None) => {}
            Err(e) => return Ok(Head::Malformed(e.to_string())),
        }
        let mut chunk = [0; 8192];
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Ok(Head::Closed);
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// Reads a claim's body: `None` when it is over [`MAX_BODY`] or not framed
/// as HTTP/1.1 allows.
async fn read_body(
    stream: &mut BoxStream,
    framing: Framing,
    mut buf: Vec<u8>,
) -> io::Result<Result<Vec<u8>, String>> {
    let over = || Err("the body is over 16 MiB".to_owned());
    let short = || io::Error::new(io::ErrorKind::UnexpectedEof, "the body ended early");
    let mut chunk = vec![0; 64 << 10];
    match framing {
        Framing::Empty => Ok(Ok(Vec::new())),
        Framing::Length(n) => {
            let Some(n) = usize::try_from(n).ok().filter(|n| *n <= MAX_BODY) else {
                return Ok(over());
            };
            while buf.len() < n {
                let got = stream.read(&mut chunk).await?;
                if got == 0 {
                    return Err(short());
                }
                buf.extend_from_slice(&chunk[..got]);
            }
            buf.truncate(n);
            Ok(Ok(buf))
        }
        Framing::Chunked => {
            let mut decoder = Chunked::new();
            let mut body = Vec::new();
            loop {
                let progress = match decoder.decode(&buf, &mut body) {
                    Ok(progress) => progress,
                    Err(e) => return Ok(Err(e.to_string())),
                };
                buf.drain(..progress.consumed);
                if body.len() > MAX_BODY {
                    return Ok(over());
                }
                if progress.end.is_some() {
                    return Ok(Ok(body));
                }
                let got = stream.read(&mut chunk).await?;
                if got == 0 {
                    return Err(short());
                }
                buf.extend_from_slice(&chunk[..got]);
            }
        }
        Framing::UntilClose => Ok(Err("the body has no length".into())),
    }
}

/// Ends a connection whose request may not have been read to its end, as
/// a claim over [`MAX_BODY`] is not: the reply sent, the write side is shut,
/// and what the claimant still sends is read and dropped until it closes or
/// `deadline`, so that a reset does not cost it the reply.
async fn linger(stream: &mut BoxStream, deadline: Instant) {
    let _ = stream.shutdown().await;
    let mut sink = vec![0; 64 << 10];
    let drain = async { while matches!(stream.read(&mut sink).await, Ok(n) if n > 0) {} };
    let _ = tokio::time::timeout_at(deadline, drain).await;
}

enum Event {
    Accepted(io::Result<BoxStream>),
    Ended(Ended),
}

impl Endpoint {
    /// The endpoint of a relay in `mode` whose claim token is `token`
    /// (FORM-29: a relay-native always has one), logging each refusal to
    /// `log`.
    #[must_use]
    pub fn new(mode: Mode, token: String, log: Arc<dyn Log>) -> Arc<Self> {
        Arc::new(Self {
            mode,
            token,
            state: Mutex::new(State::default()),
            ended: watch::channel(None).0,
            log,
        })
    }

    /// The refusal `status` with `body`, logged with its reason: an error
    /// when it spends the relay (`500`), else a warning.
    fn refuse(&self, status: u16, body: &str) -> Vec<u8> {
        let level = if status >= 500 {
            Level::Error
        } else {
            Level::Warn
        };
        self.log
            .event(level, &format!("claim request refused: {status} {body}"));
        reply(status, body)
    }

    /// Serves the endpoint on `listener` until a claim is answered `200` or
    /// `500`. The listener is taken, and closed when this returns: nothing
    /// is accepted on the claim endpoint after its 200 (CLAIM-47).
    ///
    /// # Errors
    ///
    /// The listener failed.
    pub async fn serve(
        self: &Arc<Self>,
        listener: impl Listener,
        starter: Arc<dyn Starter>,
    ) -> io::Result<Ended> {
        let mut ended = self.ended.subscribe();
        loop {
            let mut accept = listener.accept();
            let mut done = Box::pin(ended.wait_for(Option::is_some));
            let event = poll_fn(|cx| {
                if let Poll::Ready(Ok(ended)) = done.as_mut().poll(cx)
                    && let Some(ended) = ended.clone()
                {
                    return Poll::Ready(Event::Ended(ended));
                }
                accept.as_mut().poll(cx).map(Event::Accepted)
            })
            .await;
            match event {
                Event::Ended(ended) => return Ok(ended),
                Event::Accepted(stream) => {
                    let stream = stream?;
                    let endpoint = Arc::clone(self);
                    let starter = Arc::clone(&starter);
                    // A connection that fails concerns its claimant alone.
                    tokio::spawn(async move { endpoint.handle(stream, &*starter).await });
                }
            }
        }
    }

    /// Answers one connection's request.
    async fn handle(&self, mut stream: BoxStream, starter: &dyn Starter) -> io::Result<()> {
        let deadline = Instant::now() + CLAIM_TIME;
        let late = || self.refuse(400, "invalid claim: not received in time");
        let (request, rest) = match tokio::time::timeout_at(deadline, read_head(&mut stream)).await
        {
            Err(_) => return stream.write_all(&late()).await,
            Ok(head) => match head? {
                Head::Request(request, rest) => (request, rest),
                Head::Closed => return Ok(()),
                Head::Malformed(why) => {
                    return stream
                        .write_all(&self.refuse(400, &format!("malformed request: {why}")))
                        .await;
                }
            },
        };
        let path = request.target.split('?').next().unwrap_or_default();
        let answer = if !matches!(path, "/v1/tunnel" | "/v1/claim") {
            self.refuse(404, "not found")
        } else if request.method != "POST" {
            self.refuse(405, "POST only")
        } else if !self.authorized(&request) {
            self.refuse(401, "unauthorized")
        } else if path == "/v1/tunnel" {
            return self.tunnel(stream, &request, rest).await;
        } else {
            // A claim that is answered writes its own answer.
            self.claim(&mut stream, &request, rest, deadline, starter)
                .await?
                .unwrap_or_default()
        };
        stream.write_all(&answer).await?;
        linger(&mut stream, deadline).await;
        Ok(())
    }

    /// Whether the request carries the token as CLAIM-8 has it; of several
    /// `Authorization` fields, the first is read.
    fn authorized(&self, request: &http::Request) -> bool {
        let want = format!("Bearer {}", self.token);
        http::values(&request.fields, "authorization")
            .next()
            .is_some_and(|got| same(got, want.as_bytes()))
    }

    async fn tunnel(
        &self,
        mut stream: BoxStream,
        request: &http::Request,
        rest: Vec<u8>,
    ) -> io::Result<()> {
        let mut state = self.state.lock().await;
        if state.tunnel_taken || state.processing || state.done {
            return stream
                .write_all(&self.refuse(409, "tunnel already open"))
                .await;
        }
        let upgrade = http::connection_has(&request.fields, "upgrade")
            && http::values(&request.fields, "upgrade")
                .next()
                .is_some_and(|v| v.eq_ignore_ascii_case(b"warden-tunnel"))
            && http::request_framing(request) == Ok(Framing::Empty);
        if !upgrade {
            return stream
                .write_all(&self.refuse(400, "invalid claim: not a tunnel upgrade"))
                .await;
        }
        state.tunnel_taken = true;
        stream
            .write_all(
                b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: warden-tunnel\r\n\r\n",
            )
            .await?;
        // A tunnel whose handshake fails is no tunnel: a claim that selects
        // it is refused, and no second one is accepted (CLAIM-15).
        state.tunnel = Tunnel::start(stream, rest).await.ok();
        Ok(())
    }

    /// Reads and starts a claim: the reply, or `None` when the connection
    /// ended before it could be given.
    async fn claim(
        &self,
        stream: &mut BoxStream,
        request: &http::Request,
        rest: Vec<u8>,
        deadline: Instant,
        starter: &dyn Starter,
    ) -> io::Result<Option<Vec<u8>>> {
        let tunnel = {
            let mut state = self.state.lock().await;
            if state.processing || state.done {
                return Ok(Some(self.refuse(409, "already claimed")));
            }
            state.processing = true;
            state.tunnel.clone()
        };
        let refused = |r: &Refusal| self.refuse(r.status(), &r.to_string());
        let body = match http::request_framing(request) {
            Err(e) => Ok(Ok(Err(e.to_string()))),
            Ok(framing) => {
                tokio::time::timeout_at(deadline, read_body(stream, framing, rest)).await
            }
        };
        let body = match body {
            Err(_) => Err(Refusal::Invalid("not received in time".into())),
            Ok(Err(_)) => {
                self.state.lock().await.processing = false;
                return Ok(None);
            }
            Ok(Ok(body)) => body.map_err(Refusal::Invalid),
        };
        let tunnel = tunnel.filter(|t| t.ended().is_none());
        let outcome = match body.and_then(|b| super::read(&b, self.mode, tunnel.is_some())) {
            Err(refusal) => Err(refusal),
            Ok(claim) => starter.start(claim, tunnel).await,
        };
        let answer = match &outcome {
            Ok(identity) => reply(200, &String::from_utf8_lossy(identity)),
            Err(r) => refused(r),
        };
        // A refused claim leaves the relay claimable (CLAIM-16, CLAIM-48)
        // before its refusal is written: a claimant that reads it and claims
        // again at once must not meet 409.
        let claimable = matches!(&outcome, Err(r) if !matches!(r, Refusal::StartFailed(_)));
        if claimable {
            self.state.lock().await.processing = false;
        }
        let written = stream.write_all(&answer).await;
        if !claimable {
            let mut state = self.state.lock().await;
            state.done = true;
            self.ended.send_replace(Some(match outcome {
                Err(Refusal::StartFailed(why)) => Ended::Spent(why),
                _ => Ended::Claimed,
            }));
        }
        written.map(|()| None)
    }
}

#[cfg(test)]
mod tests;
