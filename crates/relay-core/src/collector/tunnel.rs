//! The tunnel's transport: HTTP/2 with prior knowledge and no TLS over the
//! claim endpoint's upgraded stream, with the relay as the client
//! (`relay-claim`, Transport). One tunnel serves the relay's life (N6): when
//! its connection ends, every exchange on it fails.

use std::future::poll_fn;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};

use bytes::Bytes;
use h2::client::SendRequest;
use h2::{RecvStream, SendStream};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{mpsc, oneshot};

use super::{Body, Exchange, Head, Outcome, Piece, QUEUE, Response, Transport};
use crate::http::Field;
use crate::io::{BoxFuture, BoxStream};

/// The authority and scheme of every request on the tunnel.
const AUTHORITY: &str = "http://collector.tunnel";

/// A stream that first yields bytes already read from it.
struct Prefixed {
    prefix: Vec<u8>,
    at: usize,
    inner: BoxStream,
}

impl AsyncRead for Prefixed {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.at < self.prefix.len() {
            let n = buf.remaining().min(self.prefix.len() - self.at);
            let at = self.at;
            buf.put_slice(&self.prefix[at..at + n]);
            self.at += n;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Prefixed {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// `stream`, `prefix` first.
pub(super) fn prefixed(stream: BoxStream, prefix: Vec<u8>) -> impl crate::io::Stream {
    Prefixed {
        prefix,
        at: 0,
        inner: stream,
    }
}

/// The tunnel, once its HTTP/2 connection is up.
pub struct Tunnel {
    send: Mutex<SendRequest<Bytes>>,
    ended: Arc<OnceLock<String>>,
}

impl Tunnel {
    /// Starts HTTP/2 over `stream`, the bytes in `buffered` (read past the
    /// upgrade's head) first, and drives the connection in a task of its
    /// own.
    ///
    /// # Errors
    ///
    /// The handshake failed.
    pub async fn start(stream: BoxStream, buffered: Vec<u8>) -> Result<Arc<Self>, String> {
        let io = prefixed(stream, buffered);
        let (send, connection) = h2::client::handshake(io)
            .await
            .map_err(|e| format!("the tunnel's HTTP/2 handshake: {e}"))?;
        let ended = Arc::new(OnceLock::new());
        let end = Arc::clone(&ended);
        tokio::spawn(async move {
            let why = match connection.await {
                Ok(()) => "the tunnel closed".to_owned(),
                Err(e) => format!("the tunnel failed: {e}"),
            };
            // Set once, here alone.
            let _ = end.set(why);
        });
        Ok(Arc::new(Self {
            send: Mutex::new(send),
            ended,
        }))
    }

    /// Why the tunnel's connection has ended, once it has.
    #[must_use]
    pub fn ended(&self) -> Option<&str> {
        self.ended.get().map(String::as_str)
    }
}

impl Transport for Tunnel {
    fn open(&self, head: Head) -> BoxFuture<'_, Result<Exchange, String>> {
        Box::pin(async move {
            let send = self
                .send
                .lock()
                .map_err(|_| "the tunnel is poisoned".to_owned())?
                .clone();
            let mut send = send.ready().await.map_err(|e| format!("the tunnel: {e}"))?;
            let mut request = ::http::Request::builder()
                .method(head.method)
                .uri(format!("{AUTHORITY}{}", head.path));
            for (name, value) in &head.fields {
                request = request.header(name.as_str(), value.as_str());
            }
            if let Body::Length(n) = head.body {
                request = request.header("content-length", n.to_string());
            }
            let request = request
                .body(())
                .map_err(|e| format!("the request {}: {e}", head.path))?;
            let (response, stream) = send
                .send_request(request, head.body == Body::Empty)
                .map_err(|e| format!("the tunnel: {e}"))?;

            let (tx, reply) = oneshot::channel();
            let outcome = Outcome(Arc::new(Mutex::new(Some(tx))));
            let (pieces, queue) = mpsc::channel(QUEUE);
            let reader = tokio::spawn(read_reply(response, outcome.clone()));
            if head.body != Body::Empty {
                tokio::spawn(write_body(stream, queue, outcome));
            }
            Ok(Exchange {
                pieces: Some(pieces),
                reply,
                replied: false,
                reader: reader.abort_handle(),
            })
        })
    }
}

/// Sends `data` on `stream` as its flow control allows.
async fn send_all(stream: &mut SendStream<Bytes>, data: Vec<u8>) -> Result<(), String> {
    let mut data = Bytes::from(data);
    while !data.is_empty() {
        stream.reserve_capacity(data.len());
        let granted = poll_fn(|cx| stream.poll_capacity(cx))
            .await
            .ok_or_else(|| "the tunnel's stream closed".to_owned())?
            .map_err(|e| format!("the tunnel: {e}"))?;
        let piece = data.split_to(granted.min(data.len()));
        stream
            .send_data(piece, false)
            .map_err(|e| format!("the tunnel: {e}"))?;
    }
    Ok(())
}

async fn write_body(
    mut stream: SendStream<Bytes>,
    mut queue: mpsc::Receiver<Piece>,
    outcome: Outcome,
) {
    while let Some(piece) = queue.recv().await {
        let sent = match piece {
            Piece::Data(data) => send_all(&mut stream, data).await,
            Piece::End(trailers) if trailers.is_empty() => stream
                .send_data(Bytes::new(), true)
                .map_err(|e| format!("the tunnel: {e}")),
            Piece::End(trailers) => {
                let mut map = ::http::HeaderMap::new();
                for (name, value) in trailers {
                    match (
                        ::http::HeaderName::try_from(name),
                        ::http::HeaderValue::try_from(value),
                    ) {
                        (Ok(name), Ok(value)) => {
                            map.append(name, value);
                        }
                        _ => return outcome.report(Err("a trailer is not a field".into())),
                    }
                }
                stream
                    .send_trailers(map)
                    .map_err(|e| format!("the tunnel: {e}"))
            }
        };
        if let Err(why) = sent {
            return outcome.report(Err(why));
        }
    }
}

async fn read_reply(response: h2::client::ResponseFuture, outcome: Outcome) {
    let response = match response.await {
        Ok(response) => response,
        Err(e) => return outcome.report(Err(format!("the tunnel: {e}"))),
    };
    let (parts, mut body) = response.into_parts();
    let fields = parts
        .headers
        .iter()
        .map(|(name, value)| Field {
            name: name.as_str().to_owned(),
            value: value.as_bytes().to_vec(),
        })
        .collect();
    let (tx, rx) = mpsc::channel(QUEUE);
    outcome.report(Ok(Response {
        status: parts.status.as_u16(),
        fields,
        body: rx,
    }));
    read_body(&mut body, &tx).await;
}

async fn read_body(body: &mut RecvStream, tx: &mpsc::Sender<Result<Vec<u8>, String>>) {
    while let Some(data) = body.data().await {
        let piece = match data {
            Ok(data) => {
                // The window is given back as the data is taken.
                let _ = body.flow_control().release_capacity(data.len());
                Ok(data.to_vec())
            }
            Err(e) => Err(format!("the tunnel: {e}")),
        };
        let failed = piece.is_err();
        if tx.send(piece).await.is_err() || failed {
            return;
        }
    }
}
