//! The control plane (GUEST-35 to GUEST-40): HTTP/1.1 on port 8300, not
//! routed by `Host` and never recorded.
//!
//! `/health` and `/ca.pem` answer any method, as Go's do, and a `HEAD` with
//! the head alone (RFC 9112, section 6.3). `/v1/output`
//! streams the build's console to the collector under one budget of
//! 256 MiB for the build, reserved as the bytes arrive: the request that
//! crosses it is cut at it and answered `413` (D11). `/v1/complete`
//! completes the build as `http://artifacts/exit` does (N21). Once the
//! ledger has failed, output is refused `503 ledger unavailable`, as every
//! request the relay would record is (GUEST-46).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::io::AsyncWriteExt as _;

use crate::collector::Client;
use crate::guest;
use crate::http::{self, Framing};
use crate::ledger::writer::FailClosed;
use crate::proxy::{
    BodyReader, Complete, Conn, HEAD_TIME, HeadError, TEXT, answering, reply, reply_bytes,
};

/// The control plane's port.
pub const PORT: u16 = 8300;

/// The most console output forwarded for one build: 256 MiB (GUEST-38).
pub const MAX_OUTPUT: u64 = 256 << 20;

/// The control plane of one relay.
pub struct Control {
    client: Client,
    ca_pem: Vec<u8>,
    complete: Arc<dyn Complete>,
    failed: Arc<FailClosed>,
    /// What is left of the output budget.
    budget: AtomicU64,
}

/// Whether the connection stays open after an exchange.
type Keep = bool;

impl Control {
    /// A control plane sending output through `client`, serving `ca_pem`,
    /// completing through `complete`, refusing output once the ledger has
    /// `failed` (GUEST-46), with `output_limit` bytes of output
    /// ([`MAX_OUTPUT`] but in tests).
    #[must_use]
    pub fn new(
        client: Client,
        ca_pem: Vec<u8>,
        complete: Arc<dyn Complete>,
        failed: Arc<FailClosed>,
        output_limit: u64,
    ) -> Self {
        Self {
            client,
            ca_pem,
            complete,
            failed,
            budget: AtomicU64::new(output_limit),
        }
    }

    /// Serves one connection to its end.
    pub async fn serve(&self, conn: &mut Conn) {
        loop {
            let request = match tokio::time::timeout(HEAD_TIME, conn.request()).await {
                Err(_) | Ok(Ok(None) | Err(HeadError::Io)) => return,
                Ok(Err(HeadError::TooLarge)) => {
                    let _ = conn
                        .stream
                        .write_all(&reply(431, "request header too large", true))
                        .await;
                    return;
                }
                Ok(Err(HeadError::Malformed)) => {
                    let _ = conn
                        .stream
                        .write_all(&reply(400, "malformed request", true))
                        .await;
                    return;
                }
                Ok(Ok(Some(request))) => request,
            };
            if !self.exchange(conn, &request).await {
                return;
            }
        }
    }

    /// Takes up to `n` bytes of the budget: how many it took.
    fn reserve(&self, n: u64) -> u64 {
        let mut left = self.budget.load(Ordering::SeqCst);
        loop {
            let taken = left.min(n);
            match self.budget.compare_exchange_weak(
                left,
                left - taken,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return taken,
                Err(now) => left = now,
            }
        }
    }

    async fn send(conn: &mut Conn, bytes: &[u8], keep: Keep) -> Keep {
        conn.stream.write_all(bytes).await.is_ok() && keep
    }

    async fn exchange(&self, conn: &mut Conn, request: &http::Request) -> Keep {
        let Ok(framing) = http::request_framing(request) else {
            return Self::send(conn, &reply(400, "malformed request", true), false).await;
        };
        let keep = http::keep_alive(request, &[]);
        let path = guest::request_path(&request.target).unwrap_or_default();
        let post = request.method == "POST";
        if path == b"/v1/output" && post {
            return self.output(conn, request, framing, keep).await;
        }
        if BodyReader::new(framing).drain(conn).await.is_err() {
            return false;
        }
        let close = !keep;
        let bytes = match path.as_slice() {
            b"/v1/output" | b"/v1/complete" if !post => reply(405, "POST only", close),
            b"/v1/complete" => {
                let query = request.target.split_once('?').map(|(_, q)| q);
                let (code, error) = match guest::exit_code(query) {
                    Ok(code) => (code, None),
                    Err(value) => (1, Some(guest::unreadable_exit_code(&value))),
                };
                self.complete.complete(code, error).await;
                reply_bytes(200, TEXT, b"", close)
            }
            b"/health" => reply_bytes(200, TEXT, b"ok", close),
            b"/ca.pem" => reply_bytes(200, "application/x-pem-file", &self.ca_pem, close),
            _ => reply(404, "not found", close),
        };
        Self::send(conn, &answering(&request.method, bytes), keep).await
    }

    /// Forwards a piece of the console (GUEST-38, D11).
    async fn output(
        &self,
        conn: &mut Conn,
        request: &http::Request,
        framing: Framing,
        keep: Keep,
    ) -> Keep {
        if self.failed.cause().is_some() {
            return Self::send(conn, &reply(503, "ledger unavailable", true), false).await;
        }
        let exceeded = reply(413, "output limit exceeded", true);
        if self.budget.load(Ordering::SeqCst) == 0 {
            return Self::send(conn, &exceeded, false).await;
        }
        let content_type = http::values(&request.fields, "content-type")
            .next()
            .and_then(|v| std::str::from_utf8(v).ok());
        let mut upload = match self
            .client
            .stream("POST", "/v1/output", content_type, false)
            .await
        {
            Ok(upload) => upload,
            Err(why) => return Self::send(conn, &reply(500, &why, true), false).await,
        };
        let mut body = BodyReader::new(framing);
        let mut crossed = false;
        loop {
            let mut piece = match body.next(conn).await {
                Ok(Some(piece)) => piece,
                Ok(None) => break,
                Err(()) => return false,
            };
            let want = piece.len() as u64;
            let took = self.reserve(want);
            piece.truncate(usize::try_from(took).unwrap_or(piece.len()));
            if !piece.is_empty()
                && let Err(why) = upload.send(piece).await
            {
                return Self::send(conn, &reply(500, &why, true), false).await;
            }
            if took < want {
                crossed = true;
                break;
            }
        }
        if let Err(why) = upload.finish().await {
            return Self::send(conn, &reply(500, &why, true), false).await;
        }
        if crossed {
            return Self::send(conn, &exceeded, false).await;
        }
        Self::send(conn, &reply_bytes(200, TEXT, b"", !keep), keep).await
    }
}

#[cfg(test)]
mod tests;
