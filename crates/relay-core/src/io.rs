//! What relay-core reads and writes through: byte streams and the dialer
//! that opens them. relay-core opens no socket itself (design, Decision 9):
//! the entry point gives it these, over the kernel's sockets on the host and
//! over the relay's own stack on frames, and the tests give it memory.

use std::future::Future;
use std::io;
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
