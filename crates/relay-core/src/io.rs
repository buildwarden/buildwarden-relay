//! What relay-core reads and writes through: byte streams and the dialer
//! that opens them, datagrams, and a frame link's frames. relay-core opens no socket itself (design, Decision 9):
//! the entry point gives it these, over the kernel's sockets on the host and
//! over the relay's own stack on frames, and the tests give it memory.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// A future that can move between threads, boxed so that a trait object can
/// return it.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A byte stream: a TCP connection, a tunnel's stream, or memory.
pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Stream for T {}

/// A byte stream of any kind.
pub type BoxStream = Box<dyn Stream>;

/// Opens byte streams to `host`:`port`.
pub trait Dialer: Send + Sync {
    /// A stream to `host`:`port`; `host` is a name or an address literal.
    fn dial<'a>(&'a self, host: &'a str, port: u16) -> BoxFuture<'a, io::Result<BoxStream>>;
}

/// Accepts byte streams: a listening socket, or memory.
pub trait Listener: Send + Sync {
    /// The next stream a peer opened.
    fn accept(&self) -> BoxFuture<'_, io::Result<BoxStream>>;
}

/// A datagram socket: the relay's port 53 or 67, or one opened for an
/// exchange with one peer.
pub trait Datagrams: Send + Sync {
    /// The next datagram, and who sent it.
    fn recv(&self) -> BoxFuture<'_, io::Result<(Vec<u8>, SocketAddr)>>;
    /// Sends `bytes` to `to`.
    fn send<'a>(&'a self, bytes: &'a [u8], to: SocketAddr) -> BoxFuture<'a, io::Result<()>>;
}

/// Opens datagram sockets for exchanges with one peer.
pub trait DatagramDialer: Send + Sync {
    /// A fresh socket whose [`Datagrams::recv`] gives only what `to` sends.
    fn open(&self, to: SocketAddr) -> BoxFuture<'_, io::Result<Box<dyn Datagrams>>>;
}

/// A frame link (host mode's build link): one Ethernet frame per call, each
/// way, as the datagrams of a frame socket carry them.
pub trait Frames: Send + Sync {
    /// The next frame.
    fn recv(&self) -> BoxFuture<'_, io::Result<Vec<u8>>>;
    /// Sends `frame`. A link that drops it for the moment, as a lossy link
    /// would, answers `Ok`.
    fn send<'a>(&'a self, frame: &'a [u8]) -> BoxFuture<'a, io::Result<()>>;
}

/// A TLS stream whose write ends once the stream under it has taken every
/// record of it. A rustls stream answers a write when it holds the bytes,
/// and keeps what the stream under it cannot take at that moment until it is
/// flushed or written again: a request whose last record waits there is
/// never sent, and neither side has anything to wake it.
///
/// A write that was begun is awaited to its end: one that is given up leaves
/// the stream at no known byte, as on any stream.
pub(crate) struct Through<S> {
    stream: S,
    /// What a write the stream has answered took, until it is through.
    taken: Option<usize>,
}

impl<S> Through<S> {
    pub(crate) fn new(stream: S) -> Self {
        Self {
            stream,
            taken: None,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Through<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Through<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let taken = match self.taken {
            Some(taken) => taken,
            None => ready!(Pin::new(&mut self.stream).poll_write(cx, buf))?,
        };
        self.taken = Some(taken);
        ready!(Pin::new(&mut self.stream).poll_flush(cx))?;
        self.taken = None;
        Poll::Ready(Ok(taken))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use rustls::pki_types::ServerName;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;
    use crate::clock::{Clock, SystemClock};
    use crate::tls::{self, Authority, Interceptor};

    /// The pipe holds less than one record, so the write's end waits in
    /// rustls. The writer goes on to read, as the proxy does, and flushes
    /// nothing.
    #[test]
    fn a_write_is_through_before_its_writer_reads() {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let authority = Arc::new(Authority::new(clock.now(), None).unwrap());
        let roots = vec![authority.der().to_vec()];
        let origin = Interceptor::new(authority, clock, Box::new(|_| {}));
        let server = tokio_rustls::TlsAcceptor::from(origin.server_config().unwrap());
        let client = tokio_rustls::TlsConnector::from(tls::upstream(&roots).unwrap());
        let (near, far) = tokio::io::duplex(256);
        let exchange = async {
            tokio::spawn(async move {
                let mut stream = server.accept(far).await.unwrap();
                let mut request = [0; 4096];
                stream.read_exact(&mut request).await.unwrap();
                stream.write_all(b"response").await.unwrap();
                stream.flush().await.unwrap();
            });
            let name = ServerName::try_from("origin.test").unwrap();
            let mut stream = Through::new(client.connect(name, near).await.unwrap());
            stream.write_all(&[7; 4096]).await.unwrap();
            let mut response = [0; 8];
            stream.read_exact(&mut response).await.unwrap();
            assert_eq!(&response, b"response");
        };
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async { tokio::time::timeout(Duration::from_secs(10), exchange).await })
            .expect("the request's end was never sent");
    }
}
