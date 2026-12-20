//! What relay-core reads and writes through: byte streams and the dialer
//! that opens them, datagrams, and a frame link's frames. relay-core opens no socket itself (design, Decision 9):
//! the entry point gives it these, over the kernel's sockets on the host and
//! over the relay's own stack on frames, and the tests give it memory.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;

use tokio::io::{AsyncRead, AsyncWrite};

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
