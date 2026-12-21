//! relay-core's I/O traits over the kernel's sockets.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use nix::errno::Errno;
use relay_core::io::{BoxFuture, BoxStream, DatagramDialer, Datagrams, Dialer, Listener};
use relay_core::log::{Level, Log};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

/// How long a socket rests after a transient error before it is tried
/// again, so that running out of descriptors does not spin.
pub const PAUSE: Duration = Duration::from_millis(100);

/// Whether an accept or a receive failed for the moment, not for good: the
/// process or the system out of descriptors or memory, or an error the
/// connection or a datagram's peer brought, which Linux reports on the
/// listening socket (accept(2) asks for these to be retried).
#[must_use]
pub fn transient(e: &io::Error) -> bool {
    if matches!(
        e.kind(),
        io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionRefused
    ) {
        return true;
    }
    e.raw_os_error().map(Errno::from_raw).is_some_and(|errno| {
        // Linux's ENONET; macOS has none.
        #[cfg(target_os = "linux")]
        if errno == Errno::ENONET {
            return true;
        }
        matches!(
            errno,
            Errno::EMFILE
                | Errno::ENFILE
                | Errno::ENOBUFS
                | Errno::ENOMEM
                | Errno::EPROTO
                | Errno::ENOPROTOOPT
                | Errno::ENETDOWN
                | Errno::EHOSTDOWN
                | Errno::EHOSTUNREACH
                | Errno::EOPNOTSUPP
                | Errno::ENETUNREACH
                | Errno::EPERM
        )
    })
}

/// Runs `op` until it succeeds or fails with an error that is not
/// [`transient`], which it returns; each transient one is logged, naming
/// `what`, and followed by a [`PAUSE`].
pub async fn retrying<'a, T>(
    what: &str,
    log: &dyn Log,
    mut op: impl FnMut() -> BoxFuture<'a, io::Result<T>>,
) -> io::Result<T> {
    loop {
        match op().await {
            Err(e) if transient(&e) => {
                log.event(Level::Warn, &format!("{what}: {e}: trying again"));
                tokio::time::sleep(PAUSE).await;
            }
            done => return done,
        }
    }
}

/// Opens TCP connections through the kernel; a name goes through the
/// system's resolver (only the collector's URL gives one).
pub struct Tcp;

impl Dialer for Tcp {
    fn dial<'a>(&'a self, host: &'a str, port: u16) -> BoxFuture<'a, io::Result<BoxStream>> {
        Box::pin(async move {
            let stream = TcpStream::connect((host, port)).await?;
            stream.set_nodelay(true)?;
            Ok(Box::new(stream) as BoxStream)
        })
    }
}

/// A listening TCP socket.
pub struct Accepting(pub TcpListener);

impl Listener for Accepting {
    fn accept(&self) -> BoxFuture<'_, io::Result<BoxStream>> {
        Box::pin(async move {
            let (stream, _) = self.0.accept().await?;
            // A connection that cannot take the option is already broken
            // and fails on its own; the listener is not.
            let _ = stream.set_nodelay(true);
            Ok(Box::new(stream) as BoxStream)
        })
    }
}

/// A UDP socket that is not connected: a build-facing port 53 or 67 in
/// container and vm mode, which only Linux runs.
#[cfg(target_os = "linux")]
pub struct Udp(pub UdpSocket);

#[cfg(target_os = "linux")]
impl Datagrams for Udp {
    fn recv(&self) -> BoxFuture<'_, io::Result<(Vec<u8>, SocketAddr)>> {
        Box::pin(async move {
            let mut buf = vec![0; 65_535];
            let (n, from) = self.0.recv_from(&mut buf).await?;
            buf.truncate(n);
            Ok((buf, from))
        })
    }

    fn send<'a>(&'a self, bytes: &'a [u8], to: SocketAddr) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move { self.0.send_to(bytes, to).await.map(|_| ()) })
    }
}

/// A UDP socket connected to its one peer, as [`UdpDialer`] opens it.
///
/// It sends with `send`, not `send_to`: BSD, macOS included, refuses a
/// `sendto` that names an address on a connected socket (EISCONN), where
/// Linux accepts it. The peer is the one [`DatagramDialer::open`] was given,
/// so `to` names it already.
pub struct ConnectedUdp(pub UdpSocket);

impl Datagrams for ConnectedUdp {
    fn recv(&self) -> BoxFuture<'_, io::Result<(Vec<u8>, SocketAddr)>> {
        Box::pin(async move {
            let mut buf = vec![0; 65_535];
            let (n, from) = self.0.recv_from(&mut buf).await?;
            buf.truncate(n);
            Ok((buf, from))
        })
    }

    fn send<'a>(&'a self, bytes: &'a [u8], _to: SocketAddr) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move { self.0.send(bytes).await.map(|_| ()) })
    }
}

/// Opens a UDP socket per exchange, connected to its peer.
pub struct UdpDialer;

impl DatagramDialer for UdpDialer {
    fn open(&self, to: SocketAddr) -> BoxFuture<'_, io::Result<Box<dyn Datagrams>>> {
        Box::pin(async move {
            let any: SocketAddr = if to.is_ipv4() {
                SocketAddr::from(([0, 0, 0, 0], 0))
            } else {
                SocketAddr::from(([0u16; 8], 0))
            };
            let socket = UdpSocket::bind(any).await?;
            socket.connect(to).await?;
            Ok(Box::new(ConnectedUdp(socket)) as Box<dyn Datagrams>)
        })
    }
}

/// Binds `addr` for TCP.
///
/// # Errors
///
/// Why the port cannot be bound.
pub async fn listen(addr: SocketAddr) -> io::Result<Accepting> {
    Ok(Accepting(TcpListener::bind(addr).await?))
}

#[cfg(test)]
mod tests {
    use std::io;

    use nix::errno::Errno;

    use relay_core::io::DatagramDialer;
    use tokio::net::UdpSocket;

    use super::{UdpDialer, transient};

    /// An exchange the dialer opens reaches its peer and hears its answer.
    /// On macOS this failed with EISCONN while the dialer's socket was sent
    /// to with an address after it was connected, which Linux allows.
    #[test]
    fn a_dialed_exchange_sends_to_its_peer_and_hears_it() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap();
        runtime.block_on(async {
            let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let to = peer.local_addr().unwrap();
            let exchange = UdpDialer.open(to).await.unwrap();
            exchange.send(b"query", to).await.unwrap();
            let mut buf = [0; 16];
            let (n, from) = peer.recv_from(&mut buf).await.unwrap();
            assert_eq!(&buf[..n], b"query");
            peer.send_to(b"answer", from).await.unwrap();
            let (answer, sender) = exchange.recv().await.unwrap();
            assert_eq!(answer, b"answer");
            assert_eq!(sender, to);
        });
    }

    #[test]
    fn running_out_and_a_peer_s_errors_are_transient_and_the_rest_are_not() {
        for errno in [
            Errno::EMFILE,
            Errno::ENFILE,
            Errno::ENOBUFS,
            Errno::ENOMEM,
            Errno::ECONNABORTED,
            Errno::EINTR,
            Errno::EAGAIN,
            Errno::EPROTO,
            Errno::ENETUNREACH,
            Errno::EPERM,
        ] {
            let e = io::Error::from_raw_os_error(errno as i32);
            assert!(transient(&e), "{errno}");
        }
        for errno in [Errno::EBADF, Errno::EINVAL, Errno::ENOTSOCK, Errno::EFAULT] {
            let e = io::Error::from_raw_os_error(errno as i32);
            assert!(!transient(&e), "{errno}");
        }
        assert!(!transient(&io::Error::other("closed")));
    }
}
