//! relay-core's I/O traits over the kernel's sockets.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;

use relay_core::io::{BoxFuture, BoxStream, DatagramDialer, Datagrams, Dialer, Listener};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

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
            stream.set_nodelay(true)?;
            Ok(Box::new(stream) as BoxStream)
        })
    }
}

/// A UDP socket.
pub struct Udp(pub UdpSocket);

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
            Ok(Box::new(Udp(socket)) as Box<dyn Datagrams>)
        })
    }
}

/// Binds `addr` for TCP.
///
/// # Errors
///
/// Why the port cannot be bound.
pub async fn listen(addr: SocketAddr) -> io::Result<Arc<Accepting>> {
    Ok(Arc::new(Accepting(TcpListener::bind(addr).await?)))
}
