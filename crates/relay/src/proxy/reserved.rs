//! The reserved hosts (GUEST-17 to GUEST-34): `artifacts` and `cwd`,
//! whatever the method, served on the proxy's ports and never proxied.
//!
//! Each fixed path answers only its method (D9), and `cwd` only a `GET`:
//! any other method gets `404 not found`, unrecorded (D10); to a `HEAD`,
//! the head alone (RFC 9112, section 6.3). What the relay
//! serves from its collector (`/build-script`, `/bootstrap`, a file of
//! `cwd`) is recorded as a `GET`'s response body with status 200
//! (GUEST-49), and an artifact as an artifact record after its request's
//! head; a refused artifact closes its exchange with its status (N25). The
//! CA, its CRL and its truststores (`/ca.jks`, `/ca.p12`, served for `GET`
//! alone, GUEST-58) are not recorded (GUEST-50). The recordable paths are
//! behind the gates: `503`, unrecorded, after completion or a ledger
//! failure (Decision 12), and aborted with their connection when it fails, or
//! the completion cuts them off, while they are served (GUEST-61), while `/heartbeat`, `/exit`, `/ca.pem`,
//! `/ca.crl` and the truststores keep working.

use std::sync::Arc;

use tokio::io::AsyncWriteExt as _;

use super::{
    BodyReader, Conn, Exchange, InProgress, Keep, Proxy, TEXT, Target, answering, head_bytes,
    reply, reply_bytes, sent,
};
use crate::collector::Client;
use crate::guest::{self, Reserved};
use crate::http;
use crate::io::BoxFuture;
use crate::ledger::{Hasher, Kind, Metadata, Payload};

/// The largest artifact stored: 2 GiB (GUEST-29, N33).
pub const MAX_ARTIFACT: u64 = 1 << 31;

/// Completes the build (GUEST-21): ends the ledger, sends it, then the
/// completion, once; later calls do nothing.
pub trait Complete: Send + Sync {
    /// Completes with `code`, and `error` when the exit code could not be
    /// read (N21).
    fn complete(&self, code: i64, error: Option<String>) -> BoxFuture<'_, ()>;
}

/// What the reserved hosts are served from.
pub struct Guest {
    /// The collector, for inputs and artifacts.
    pub client: Client,
    /// The CA's certificate as PEM, the claim reply's `ca_cert`.
    pub ca_pem: Vec<u8>,
    /// The CA's CRL, DER.
    pub ca_crl: Vec<u8>,
    /// The CA's certificate as a JKS truststore, `/ca.jks` (GUEST-59).
    pub ca_jks: Vec<u8>,
    /// The CA's certificate as a PKCS #12 truststore, `/ca.p12` (GUEST-60).
    pub ca_p12: Vec<u8>,
    /// The completion `/exit` asks for.
    pub complete: Arc<dyn Complete>,
    /// The largest artifact stored: [`MAX_ARTIFACT`] but in tests.
    pub artifact_limit: u64,
}

/// The fixed paths of `artifacts` (GUEST-30), each with its one method.
const FIXED: [(&str, &str); 6] = [
    ("/heartbeat", "GET"),
    ("/exit", "POST"),
    ("/ca.pem", "GET"),
    ("/ca.crl", "GET"),
    ("/build-script", "GET"),
    ("/bootstrap", "GET"),
];

/// An input the relay fetches from its collector.
struct Input<'a> {
    /// The collector path.
    fetch: &'a str,
    /// The `404`'s line when there is none.
    missing: &'a str,
    /// Its `Content-Type`; `None` for `cwd`, which tells a file from a
    /// listing by the collector's `Warden-Context`.
    content_type: Option<&'a str>,
}

/// Why an artifact was not stored.
enum Refused {
    /// Over the limit: `413`.
    TooLarge,
    /// The collector did not store it: `500`.
    Storage,
    /// The build's stream failed: nothing to answer.
    Gone,
}

impl Proxy {
    /// Serves a request for a reserved host: whether the connection stays
    /// open.
    pub(super) async fn reserved(
        &self,
        conn: &mut Conn,
        request: &http::Request,
        target: &Target,
        host: Reserved,
    ) -> Keep {
        self.serve_reserved(conn, request, target, host)
            .await
            .unwrap_or(false)
    }

    async fn send(conn: &mut Conn, bytes: &[u8], keep: bool) -> Result<Keep, String> {
        Ok(conn.stream.write_all(bytes).await.is_ok() && keep)
    }

    async fn serve_reserved(
        &self,
        conn: &mut Conn,
        request: &http::Request,
        target: &Target,
        host: Reserved,
    ) -> Result<Keep, String> {
        // The relay's own replies here can answer a `HEAD`: with no body.
        let own = |status, line, close| answering(&request.method, reply(status, line, close));
        let Ok(framing) = http::request_framing(request) else {
            return Self::send(conn, &own(400, "malformed request", true), false).await;
        };
        let Some(path) = guest::request_path(&target.path) else {
            return Self::send(conn, &own(404, "not found", true), false).await;
        };
        let keep = http::keep_alive(request, &[]);
        let method = request.method.as_str();
        let fixed = FIXED.iter().find(|(p, _)| p.as_bytes() == path.as_slice());
        if host == Reserved::Artifacts && fixed.is_none() && method == "POST" {
            return self.artifact(conn, request, target, framing, &path).await;
        }
        let mut body = BodyReader::new(framing);
        if body.drain(conn).await.is_err() {
            return Ok(false);
        }
        if host == Reserved::Cwd {
            if method != "GET" {
                return Self::send(conn, &own(404, "not found", !keep), keep).await;
            }
            let Some(fetch) = guest::context_fetch_path(&path) else {
                return Self::send(conn, &own(403, "forbidden", !keep), keep).await;
            };
            let shown = String::from_utf8_lossy(path.strip_prefix(b"/").unwrap_or(&path));
            let missing = format!("not found: {shown}");
            let input = Input {
                fetch: &fetch,
                missing: &missing,
                content_type: None,
            };
            return self.input(conn, request, target, &input, keep).await;
        }
        // The truststore paths (GUEST-58) answer a `GET` alone, unrecorded
        // (GUEST-50); a `POST` to one was an upload above, since they are
        // not fixed paths and reserve no name (GUEST-31).
        if method == "GET" {
            let store = match path.as_slice() {
                b"/ca.jks" => Some(("application/x-java-keystore", &self.guest.ca_jks)),
                b"/ca.p12" => Some(("application/x-pkcs12", &self.guest.ca_p12)),
                _ => None,
            };
            if let Some((content_type, bytes)) = store {
                let bytes = reply_bytes(200, content_type, bytes, !keep);
                return Self::send(conn, &bytes, keep).await;
            }
        }
        let Some((fixed, _)) = fixed.filter(|(_, m)| *m == method) else {
            return Self::send(conn, &own(404, "not found", !keep), keep).await;
        };
        match *fixed {
            "/heartbeat" => {
                self.activity.touch();
                Self::send(conn, &own(200, "ok", !keep), keep).await
            }
            "/exit" => {
                let query = target.path.split_once('?').map(|(_, q)| q);
                let (code, error) = match guest::exit_code(query) {
                    Ok(code) => (code, None),
                    Err(value) => (1, Some(guest::unreadable_exit_code(&value))),
                };
                self.guest.complete.complete(code, error).await;
                Self::send(conn, &own(200, "ok", !keep), keep).await
            }
            "/ca.pem" => {
                let bytes = reply_bytes(200, "application/x-pem-file", &self.guest.ca_pem, !keep);
                Self::send(conn, &bytes, keep).await
            }
            "/ca.crl" => {
                let bytes = reply_bytes(200, "application/pkix-crl", &self.guest.ca_crl, !keep);
                Self::send(conn, &bytes, keep).await
            }
            "/build-script" => {
                let input = Input {
                    fetch: "/v1/build-script",
                    missing: "build script unavailable",
                    content_type: Some("application/octet-stream"),
                };
                self.input(conn, request, target, &input, keep).await
            }
            _ => {
                let input = Input {
                    fetch: "/v1/bootstrap",
                    missing: "no bootstrap config",
                    content_type: Some("application/json"),
                };
                self.input(conn, request, target, &input, keep).await
            }
        }
    }

    /// Serves an input from the collector (GUEST-25, GUEST-26, GUEST-34):
    /// `404` with `missing` when there is none; a listing of `cwd`
    /// unrecorded; anything else recorded as the body of a `GET`'s 200.
    async fn input(
        &self,
        conn: &mut Conn,
        request: &http::Request,
        target: &Target,
        input: &Input<'_>,
        keep: bool,
    ) -> Result<Keep, String> {
        if let Some(why) = self.gates.refusal() {
            return Self::send(conn, &reply(503, why, true), false).await;
        }
        let progress = self.gates.exchange();
        let served = async {
            let keep = self
                .serve_input(conn, request, target, input, keep, &progress)
                .await?;
            sent(conn, keep).await
        };
        self.gates
            .recording(&progress, served)
            .await
            .unwrap_or(Ok(false))
    }

    /// Serves an input the gates let through: aborted, with its connection,
    /// if the ledger's stream fails or the completion cuts it off meanwhile.
    /// It is recorded, and so `progress`, once the collector has it.
    async fn serve_input(
        &self,
        conn: &mut Conn,
        request: &http::Request,
        target: &Target,
        input: &Input<'_>,
        keep: bool,
        progress: &InProgress<'_>,
    ) -> Result<Keep, String> {
        let Input {
            fetch,
            missing,
            content_type,
        } = *input;
        let Ok(mut response) = self.guest.client.fetch(fetch).await else {
            // The collector's failure is a 404 (N24).
            return Self::send(conn, &reply(404, missing, !keep), keep).await;
        };
        let listing = content_type.is_none()
            && response
                .field("warden-context")
                .is_some_and(|v| v.eq_ignore_ascii_case(b"list"));
        let content_type = match (content_type, listing) {
            (Some(t), _) => t,
            (None, true) => "text/plain",
            (None, false) => "application/octet-stream",
        };
        let length = response
            .field("content-length")
            .and_then(|v| std::str::from_utf8(v).ok())
            .and_then(|v| v.parse::<u64>().ok());
        let exchange = if listing {
            None
        } else {
            if let Err(why) = progress.begin() {
                return Self::send(conn, &reply(503, why, true), false).await;
            }
            let protocol = format!("HTTP/1.{}", request.minor);
            let meta = Metadata::http_open("GET", &target.url, &protocol);
            let channel = self.writer.open(Some(meta)).await?;
            Some(Exchange {
                writer: &self.writer,
                channel,
                progress,
            })
        };
        let mut hashed = Hasher::new();
        // What completes the response, sent once its close is recorded.
        let last = if let Some(len) = length {
            // Streamed, its length known: the head, then each piece as it
            // comes, but for the one that completes it.
            let mut last = head_bytes(200, content_type, len, !keep);
            while hashed.len() < len {
                let sent = std::mem::take(&mut last);
                if conn.stream.write_all(&sent).await.is_err() {
                    break;
                }
                let Ok(Some(piece)) = response.chunk().await else {
                    break;
                };
                hashed.update(&piece);
                last = piece;
            }
            last
        } else {
            // Read whole, to give its length.
            let mut bytes = Vec::new();
            loop {
                match response.chunk().await {
                    Ok(Some(piece)) => bytes.extend_from_slice(&piece),
                    Ok(None) => break,
                    Err(_) => {
                        if let Some(exchange) = &exchange {
                            exchange.close(Hasher::new(), 404).await?;
                        }
                        return Self::send(conn, &reply(404, missing, !keep), keep).await;
                    }
                }
            }
            hashed.update(&bytes);
            reply_bytes(200, content_type, &bytes, !keep)
        };
        // An input cut short, by either side, ends the connection.
        let whole = length.is_none_or(|len| hashed.len() == len);
        let sent = match exchange {
            Some(exchange) => exchange.end(conn, hashed, 200, &last).await?,
            None => conn.stream.write_all(&last).await.is_ok(),
        };
        Ok(sent && whole && keep)
    }

    /// Stores an artifact (GUEST-27 to GUEST-29).
    async fn artifact(
        &self,
        conn: &mut Conn,
        request: &http::Request,
        target: &Target,
        framing: http::Framing,
        path: &[u8],
    ) -> Result<Keep, String> {
        let keep = http::keep_alive(request, &[]);
        let Some(name) = guest::artifact_name(path) else {
            // Its body is not read: the connection closes.
            return Self::send(conn, &reply(400, "invalid artifact name", true), false).await;
        };
        let progress = self.gates.exchange();
        if let Err(why) = progress.begin() {
            return Self::send(conn, &reply(503, why, true), false).await;
        }
        let stored = async {
            let exchange = self.open(request, &target.url, &progress).await?;
            let keep = self
                .store_artifact(conn, request, &exchange, framing, &name, keep)
                .await?;
            sent(conn, keep).await
        };
        self.gates
            .recording(&progress, stored)
            .await
            .unwrap_or(Ok(false))
    }

    /// Stores an artifact the gates let through: aborted, with its
    /// connection, if the ledger's stream fails or the completion cuts it off
    /// meanwhile.
    async fn store_artifact(
        &self,
        conn: &mut Conn,
        request: &http::Request,
        exchange: &Exchange<'_>,
        framing: http::Framing,
        name: &str,
        keep: bool,
    ) -> Result<Keep, String> {
        let limit = self.guest.artifact_limit;
        let stored = if matches!(framing, http::Framing::Length(n) if n > limit) {
            Err(Refused::TooLarge)
        } else {
            if http::list(&request.fields, "expect")
                .iter()
                .any(|e| e.eq_ignore_ascii_case(b"100-continue"))
                && request.minor >= 1
                && conn
                    .stream
                    .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                    .await
                    .is_err()
            {
                return Ok(false);
            }
            self.store(conn, name, framing, limit).await
        };
        match stored {
            Ok(hashed) => {
                let size = hashed.len();
                let meta = Metadata::artifact(name);
                exchange
                    .last(Kind::Artifact, Payload::outbound(hashed), meta)
                    .await?;
                let line = format!("artifact stored: {name} ({size} bytes)");
                Self::send(conn, &reply(200, &line, !keep), keep).await
            }
            Err(refused) => {
                // A refused artifact closes its exchange (N25).
                let (status, bytes, gone) = match refused {
                    Refused::TooLarge => {
                        (413, reply(413, "artifact size limit exceeded", true), false)
                    }
                    Refused::Storage => {
                        (500, reply_bytes(500, TEXT, b"storage error", true), false)
                    }
                    Refused::Gone => (0, Vec::new(), true),
                };
                if gone {
                    return Ok(false);
                }
                let meta = Metadata::http_body(Some(status));
                exchange.last(Kind::Close, Payload::NONE, meta).await?;
                Self::send(conn, &bytes, false).await
            }
        }
    }

    /// Streams the artifact's body to the collector, counting and hashing
    /// it.
    async fn store(
        &self,
        conn: &mut Conn,
        name: &str,
        framing: http::Framing,
        limit: u64,
    ) -> Result<Hasher, Refused> {
        let mut upload = self
            .guest
            .client
            .upload(&format!("/v1/artifacts/{name}"), false)
            .await
            .map_err(|_| Refused::Storage)?;
        let mut hashed = Hasher::new();
        let mut body = BodyReader::new(framing);
        while let Some(piece) = body.next(conn).await.map_err(|()| Refused::Gone)? {
            hashed.update(&piece);
            if hashed.len() > limit {
                return Err(Refused::TooLarge);
            }
            upload.send(piece).await.map_err(|_| Refused::Storage)?;
        }
        upload.finish().await.map_err(|_| Refused::Storage)?;
        Ok(hashed)
    }
}
