//! relay-core's I/O traits over the sockets of Hermit's own stack.
//!
//! tokio's `net` does not compile for Hermit, and a reactor on the kernel's
//! `poll` cannot be woken reliably: every wait leaves a waker behind in the
//! event descriptor that would wake it, and a write wakes the oldest one
//! only, whose wait is long over. So each socket's blocking calls are made on
//! small threads of its own, and channels carry the bytes between them and
//! the runtime's one thread, which no socket's call blocks. A thread rings
//! the runtime's bell after it gives or takes anything (runtime.rs). Every
//! deadline is tokio's.
//!
//! The kernel gives no way to end a blocked call. A TCP connection's ends
//! with the connection; a UDP socket's never does, so the sockets are kept
//! and used again ([`UdpDialer`]); and the listener is asked rather than
//! waited on ([`Accepting`]).

use std::io::{self, Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, UdpSocket};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};

use relay_core::io::{BoxFuture, BoxStream, DatagramDialer, Datagrams, Dialer, Listener};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};

use crate::runtime::{TICK, aside, ring};

/// The most TCP connections the relay has opened at once, those still
/// connecting or closing included: each holds two threads and 128 KiB of the
/// kernel's buffers, and one to an address that never answers is held for
/// good, since the kernel tries it for ever. Past it, a connection waits for
/// its turn.
const MAX_DIALED: usize = 256;

/// The most UDP exchanges at once. Past it, one waits for its turn.
const MAX_EXCHANGES: usize = 64;

/// The most bytes one read or write moves: the kernel's own buffer.
const CHUNK: usize = 64 * 1024;

/// The chunks that wait between a connection's thread and the runtime.
const CHUNKS: usize = 2;

/// How long a dropped connection's peer may go on sending before the relay
/// stops reading what it sends.
const LINGER: Duration = Duration::from_mins(1);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The TCP connections not yet closed.
static OPEN: AtomicUsize = AtomicUsize::new(0);

/// Waits until every TCP connection is closed, for at most `limit`: a
/// machine that powers off sends nothing more, so what the relay wrote last
/// has to be on its way before.
pub async fn settle(limit: Duration) {
    let started = Instant::now();
    while OPEN.load(Ordering::SeqCst) > 0 && started.elapsed() < limit {
        tokio::time::sleep(TICK).await;
    }
}

/// One count of [`OPEN`].
struct Counted;

impl Counted {
    fn new() -> Self {
        OPEN.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        OPEN.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A TCP connection as its two threads share it. The kernel's close waits
/// for the peer's, so the last of the threads drops it, and never the
/// runtime's. The fields are dropped in this order: the socket first.
struct Connection {
    socket: std::net::TcpStream,
    /// Whether the relay has finished sending.
    finished: AtomicBool,
    /// Its place among the [`MAX_DIALED`], if the relay opened it.
    _place: Option<OwnedSemaphorePermit>,
    _open: Counted,
}

impl Connection {
    /// Gives `to` what the peer sends, until it finishes; and once nobody
    /// takes it any more, reads on to the peer's end, since a full buffer
    /// would keep that end from ever arriving.
    fn read(&self, to: &mpsc::Sender<io::Result<Vec<u8>>>) {
        let mut chunk = vec![0; CHUNK];
        let mut dropped = None;
        loop {
            let read = match (&self.socket).read(&mut chunk) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Ok(0) if self.reset() => Err(io::ErrorKind::ConnectionReset.into()),
                Ok(0) => return,
                read => read.map(|n| chunk.get(..n).unwrap_or_default().to_vec()),
            };
            let failed = read.is_err();
            if dropped.is_none() && to.blocking_send(read).is_err() {
                dropped = Some(Instant::now());
            }
            ring();
            if failed || dropped.is_some_and(|at| at.elapsed() > LINGER) {
                return;
            }
        }
    }

    /// Whether a connection that reads as ended was reset: Hermit does not
    /// tell the two apart. A reset one is closed on both sides, which only a
    /// refused shutdown says; one whose peer finished is still open on the
    /// relay's side, until the relay finishes too. The shutdown changes
    /// nothing once the end is read.
    fn reset(&self) -> bool {
        !self.finished.load(Ordering::SeqCst)
            && self
                .socket
                .shutdown(Shutdown::Read)
                .is_err_and(|e| e.kind() == io::ErrorKind::NotConnected)
    }

    /// Sends the peer what `from` gives, and then the relay's end; or keeps
    /// in `failed` why it could not.
    fn write(&self, mut from: mpsc::Receiver<Vec<u8>>, failed: &Mutex<Option<io::Error>>) {
        while let Some(chunk) = from.blocking_recv() {
            ring();
            if let Err(e) = (&self.socket).write_all(&chunk) {
                // Before the channel closes, which is what the runtime sees.
                *lock(failed) = Some(e);
                break;
            }
        }
        self.finished.store(true, Ordering::SeqCst);
        // Refused when the peer is gone: there is nothing left to finish.
        let _ = self.socket.shutdown(Shutdown::Write);
    }
}

/// The runtime's end of a TCP connection. Dropped, it finishes sending what
/// it took, and the connection closes when its peer has finished too.
pub struct TcpStream {
    incoming: mpsc::Receiver<io::Result<Vec<u8>>>,
    /// The chunk being read, and how much of it was.
    chunk: (Vec<u8>, usize),
    /// Gone once the relay has finished sending.
    outgoing: Option<mpsc::Sender<Vec<u8>>>,
    /// The wait for room among the outgoing chunks, once a write began one.
    room: Option<BoxFuture<'static, Option<mpsc::OwnedPermit<Vec<u8>>>>>,
    /// Why the connection can be written no more.
    failed: Arc<Mutex<Option<io::Error>>>,
}

/// What a connection's reading thread is given: the connection, and where
/// what it reads goes.
type Reading = (Arc<Connection>, mpsc::Sender<io::Result<Vec<u8>>>);

impl TcpStream {
    /// The runtime's end of `socket`, whose writing thread runs, and what
    /// its reading thread needs, which the caller runs.
    fn new(
        socket: std::net::TcpStream,
        place: Option<OwnedSemaphorePermit>,
    ) -> io::Result<(Self, Reading)> {
        // `false` turns Nagle's algorithm off: Hermit gives the option's
        // value to smoltcp's `set_nagle_enabled` as it is, so it means the
        // opposite of what it means elsewhere. A connection that cannot
        // take it is already broken, and fails on its own.
        let _ = socket.set_nodelay(cfg!(not(target_os = "hermit")));
        let connection = Arc::new(Connection {
            socket,
            finished: AtomicBool::new(false),
            _place: place,
            _open: Counted::new(),
        });
        let (read, incoming) = mpsc::channel(CHUNKS);
        let (outgoing, write) = mpsc::channel(CHUNKS);
        let failed = Arc::default();
        let (writer, why) = (Arc::clone(&connection), Arc::clone(&failed));
        aside(move || writer.write(write, &why))?;
        let stream = Self {
            incoming,
            chunk: (Vec::new(), 0),
            outgoing: Some(outgoing),
            room: None,
            failed,
        };
        Ok((stream, (connection, read)))
    }
}

impl AsyncRead for TcpStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.chunk.1 == self.chunk.0.len() {
            match ready!(self.incoming.poll_recv(cx)) {
                Some(chunk) => self.chunk = (chunk?, 0),
                None => return Poll::Ready(Ok(())),
            }
        }
        let (chunk, read) = &mut self.chunk;
        let unread = chunk.get(*read..).unwrap_or_default();
        let n = unread.len().min(buf.remaining());
        buf.put_slice(unread.get(..n).unwrap_or_default());
        *read += n;
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for TcpStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let Some(outgoing) = self.outgoing.clone() else {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        };
        let room = self
            .room
            .get_or_insert_with(|| Box::pin(async { outgoing.reserve_owned().await.ok() }));
        let permit = ready!(room.as_mut().poll(cx));
        self.room = None;
        let Some(permit) = permit else {
            let why = lock(&self.failed).take();
            return Poll::Ready(Err(why.unwrap_or(io::ErrorKind::BrokenPipe.into())));
        };
        let chunk = bytes.get(..CHUNK).unwrap_or(bytes);
        permit.send(chunk.to_vec());
        Poll::Ready(Ok(chunk.len()))
    }

    /// What was taken is sent without being asked for.
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        // The thread that writes ends with its channel, whose last senders
        // these are.
        self.room = None;
        self.outgoing = None;
        Poll::Ready(Ok(()))
    }
}

/// The claim's listening TCP socket. It is asked for a connection on a
/// timer, not waited on: a thread that waited could not be told to stop, and
/// would keep the socket open past the claim (CLAIM-47).
pub struct Accepting(Option<std::net::TcpListener>);

/// Binds `addr` for TCP.
///
/// # Errors
///
/// Why the port cannot be bound.
pub fn listen(addr: SocketAddr) -> io::Result<Accepting> {
    let socket = std::net::TcpListener::bind(addr)?;
    socket.set_nonblocking(true)?;
    Ok(Accepting(Some(socket)))
}

impl Listener for Accepting {
    fn accept(&self) -> BoxFuture<'_, io::Result<BoxStream>> {
        Box::pin(async move {
            let socket = loop {
                let accepted = self
                    .0
                    .as_ref()
                    .map(std::net::TcpListener::accept)
                    .ok_or(io::ErrorKind::NotConnected)?;
                match accepted {
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        tokio::time::sleep(TICK).await;
                    }
                    accepted => break accepted?.0,
                }
            };
            // On Hermit a connection starts as its listener is.
            socket.set_nonblocking(false)?;
            let (stream, (connection, read)) = TcpStream::new(socket, None)?;
            aside(move || connection.read(&read))?;
            Ok(Box::new(stream) as BoxStream)
        })
    }
}

impl Drop for Accepting {
    fn drop(&mut self) {
        // Closed when this returns, but for a connection that began and was
        // never accepted, which can hold the kernel's close. The wait is a
        // sleep: one with a deadline is not safe on Hermit (runtime.rs).
        let closed = Arc::new(AtomicBool::new(false));
        let (socket, done) = (self.0.take(), Arc::clone(&closed));
        let _ = aside(move || {
            drop(socket);
            done.store(true, Ordering::SeqCst);
        });
        for _ in 0..10 {
            if closed.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(TICK);
        }
    }
}

/// Opens TCP connections through the kernel.
pub struct Tcp {
    places: Arc<Semaphore>,
}

impl Default for Tcp {
    fn default() -> Self {
        Self {
            places: Arc::new(Semaphore::new(MAX_DIALED)),
        }
    }
}

/// Connects to `to`, blocking.
fn connect(to: SocketAddr) -> io::Result<std::net::TcpStream> {
    /// Hermit's error for a connection its peer refused or reset.
    const EFAULT: i32 = 14;
    /// Hermit's error for a local port it could not use: it counts its
    /// ephemeral ports up from 49152 and past 65535, to 0.
    const EIO: i32 = 5;
    let connected = match std::net::TcpStream::connect(to) {
        Err(e) if e.raw_os_error() == Some(EIO) => std::net::TcpStream::connect(to),
        done => done,
    };
    connected.map_err(|e| match e.raw_os_error() {
        Some(EFAULT) => io::ErrorKind::ConnectionRefused.into(),
        _ => e,
    })
}

impl Dialer for Tcp {
    /// `host` is an address: relay-core resolves every name.
    fn dial<'a>(&'a self, host: &'a str, port: u16) -> BoxFuture<'a, io::Result<BoxStream>> {
        Box::pin(async move {
            let host: IpAddr = host
                .parse()
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "not an address"))?;
            let place = Arc::clone(&self.places)
                .acquire_owned()
                .await
                .map_err(io::Error::other)?;
            let (connected, wait) = oneshot::channel();
            aside(move || {
                let opened = connect(SocketAddr::new(host, port))
                    .and_then(|socket| TcpStream::new(socket, Some(place)));
                match opened {
                    Err(e) => drop(connected.send(Err(e))),
                    Ok((stream, (connection, read))) => {
                        // Past the dialer's time nobody waits: the stream is
                        // dropped here, and the connection closes.
                        drop(connected.send(Ok(stream)));
                        ring();
                        connection.read(&read);
                    }
                }
            })?;
            let stream = wait.await.map_err(io::Error::other)??;
            Ok(Box::new(stream) as BoxStream)
        })
    }
}

/// A datagram, and who sent it or whom it is for.
type Datagram = (Vec<u8>, SocketAddr);

/// The datagrams that wait for a thread, each way: past it they are lost, as
/// any may be.
const WAITING: usize = 8;

/// A UDP socket with a thread for each way, for one exchange at a time.
struct Port {
    send: mpsc::Sender<Datagram>,
    /// Where what arrives goes: the exchange, or nowhere between two.
    exchange: Mutex<Option<mpsc::Sender<io::Result<Datagram>>>>,
    /// Whether the socket failed, and no exchange can use it again.
    dead: AtomicBool,
}

impl Port {
    fn open() -> io::Result<Arc<Self>> {
        let socket = Arc::new(bind_udp()?);
        let (send, mut waiting) = mpsc::channel::<Datagram>(WAITING);
        let port = Arc::new(Self {
            send,
            exchange: Mutex::default(),
            dead: AtomicBool::new(false),
        });
        let (sender, receiver) = (Arc::clone(&socket), Arc::clone(&port));
        // A thread for sending too: the kernel's send blocks while its queue
        // is full, which it is when nobody answers for the peer's address.
        aside(move || {
            while let Some((bytes, to)) = waiting.blocking_recv() {
                let _ = sender.send_to(&bytes, to);
            }
        })?;
        aside(move || receiver.receive(&socket))?;
        Ok(port)
    }

    fn receive(&self, socket: &UdpSocket) {
        let mut datagram = vec![0; 65_535];
        loop {
            let received = socket
                .recv_from(&mut datagram)
                .map(|(n, from)| (datagram.get(..n).unwrap_or_default().to_vec(), from));
            let failed = received.is_err();
            self.dead.store(failed, Ordering::SeqCst);
            if let Some(exchange) = &*lock(&self.exchange) {
                let _ = exchange.try_send(received);
            }
            ring();
            if failed {
                return;
            }
        }
    }
}

/// Binds a UDP socket to a port of the relay's choosing, drawn at random so
/// that nobody off the path can guess where an answer goes: Hermit gives a
/// socket bound to port 0 none.
fn bind_udp() -> io::Result<UdpSocket> {
    /// The first of the ephemeral ports (RFC 6335).
    const EPHEMERAL: u16 = 49_152;
    let mut tries = 0;
    loop {
        let drawn = relay_core::start::random().map_err(io::Error::other)?;
        let port = EPHEMERAL | u16::from_be_bytes(drawn);
        tries += 1;
        match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)) {
            Err(e) if e.kind() == io::ErrorKind::AddrInUse && tries < 16 => {}
            done => return done,
        }
    }
}

/// Gives each exchange with a peer a UDP socket that no other has at the
/// time. A socket is kept for the next exchange, since the thread that waits
/// for its datagrams cannot be stopped.
pub struct UdpDialer {
    idle: Arc<Mutex<Vec<Arc<Port>>>>,
    places: Arc<Semaphore>,
}

impl Default for UdpDialer {
    fn default() -> Self {
        Self {
            idle: Arc::default(),
            places: Arc::new(Semaphore::new(MAX_EXCHANGES)),
        }
    }
}

/// An exchange with one peer.
struct Exchange {
    port: Arc<Port>,
    peer: SocketAddr,
    received: tokio::sync::Mutex<mpsc::Receiver<io::Result<Datagram>>>,
    idle: Arc<Mutex<Vec<Arc<Port>>>>,
    _place: OwnedSemaphorePermit,
}

impl DatagramDialer for UdpDialer {
    fn open(&self, to: SocketAddr) -> BoxFuture<'_, io::Result<Box<dyn Datagrams>>> {
        Box::pin(async move {
            let place = Arc::clone(&self.places)
                .acquire_owned()
                .await
                .map_err(io::Error::other)?;
            let kept = lock(&self.idle).pop();
            let port = kept.map_or_else(Port::open, Ok)?;
            let (give, received) = mpsc::channel(WAITING);
            *lock(&port.exchange) = Some(give);
            Ok(Box::new(Exchange {
                port,
                peer: to,
                received: tokio::sync::Mutex::new(received),
                idle: Arc::clone(&self.idle),
                _place: place,
            }) as Box<dyn Datagrams>)
        })
    }
}

impl Datagrams for Exchange {
    /// The peer is told apart here, and the socket is not connected to it: a
    /// kept one has another peer next.
    fn recv(&self) -> BoxFuture<'_, io::Result<Datagram>> {
        Box::pin(async move {
            let mut received = self.received.lock().await;
            loop {
                match received.recv().await {
                    Some(Ok((_, from))) if from != self.peer => {}
                    Some(received) => return received,
                    None => return Err(io::ErrorKind::NotConnected.into()),
                }
            }
        })
    }

    fn send<'a>(&'a self, bytes: &'a [u8], to: SocketAddr) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            let _ = self.port.send.try_send((bytes.to_vec(), to));
            Ok(())
        })
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        *lock(&self.port.exchange) = None;
        if !self.port.dead.load(Ordering::SeqCst) {
            lock(&self.idle).push(Arc::clone(&self.port));
        }
    }
}

/// On the host's sockets: what Hermit alone does (its waits, its errors) is
/// held by the conformance suites.
#[cfg(test)]
mod tests {
    use std::io::ErrorKind;
    use std::net::TcpListener;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    fn run<F: Future>(test: F) -> F::Output {
        crate::runtime::build().unwrap().block_on(async {
            tokio::time::timeout(Duration::from_secs(20), test)
                .await
                .unwrap()
        })
    }

    const ANY: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

    /// A listener of the relay's, and its port.
    fn listening() -> (Accepting, u16) {
        let listener = listen(ANY).unwrap();
        let port = listener.0.as_ref().unwrap().local_addr().unwrap().port();
        (listener, port)
    }

    /// A stream of `tcp`'s and the peer's end of it.
    async fn dialed(tcp: &Tcp) -> (BoxStream, std::net::TcpStream) {
        let origin = TcpListener::bind(ANY).unwrap();
        let port = origin.local_addr().unwrap().port();
        let stream = tcp.dial("127.0.0.1", port).await.unwrap();
        (stream, origin.accept().unwrap().0)
    }

    /// Both ways at once and past every buffer, so that each direction waits
    /// for its thread many times over.
    #[test]
    fn a_dialed_and_an_accepted_stream_carry_more_than_the_buffers_hold() {
        const BYTES: usize = 8 << 20;
        run(async {
            let (listener, port) = listening();
            tokio::spawn(async move {
                let (mut from, mut to) = tokio::io::split(listener.accept().await.unwrap());
                tokio::io::copy(&mut from, &mut to).await.unwrap();
                to.shutdown().await.unwrap();
            });
            let stream = Tcp::default().dial("127.0.0.1", port).await.unwrap();
            let (mut from, mut to) = tokio::io::split(stream);
            let sent: Vec<u8> = (0..=250).cycle().take(BYTES).collect();
            let expected = sent.clone();
            tokio::spawn(async move {
                to.write_all(&sent).await.unwrap();
                to.shutdown().await.unwrap();
            });
            let mut echoed = Vec::new();
            from.read_to_end(&mut echoed).await.unwrap();
            assert!(echoed == expected, "{} bytes came back", echoed.len());
        });
    }

    #[test]
    fn a_dropped_listener_refuses_connections() {
        run(async {
            let (listener, port) = listening();
            drop(listener);
            let refused = Tcp::default().dial("127.0.0.1", port).await;
            assert_eq!(refused.err().unwrap().kind(), ErrorKind::ConnectionRefused);
        });
    }

    /// The relay's end is dropped with the peer still sending: what it wrote
    /// arrives, then its end, and the peer gets all of its own out. Its place
    /// comes back only once the connection is closed.
    #[test]
    fn a_dropped_stream_finishes_and_drains_its_peer() {
        run(async {
            let tcp = Tcp::default();
            let (mut stream, mut peer) = dialed(&tcp).await;
            stream.write_all(b"last").await.unwrap();
            drop(stream);
            assert_eq!(tcp.places.available_permits(), MAX_DIALED - 1);
            let peer = std::thread::spawn(move || {
                peer.write_all(&vec![7; 8 << 20]).unwrap();
                peer.shutdown(Shutdown::Write).unwrap();
                let mut last = Vec::new();
                peer.read_to_end(&mut last).unwrap();
                last
            });
            assert_eq!(peer.join().unwrap(), b"last");
            settle(Duration::from_secs(10)).await;
            assert_eq!(tcp.places.available_permits(), MAX_DIALED);
        });
    }

    #[test]
    fn a_write_after_the_peer_is_gone_fails() {
        run(async {
            let (mut stream, peer) = dialed(&Tcp::default()).await;
            drop(peer);
            // The first may still be taken: the peer's refusal comes after.
            let failed = loop {
                if let Err(e) = stream.write_all(b"x").await {
                    break e;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            };
            assert!(
                matches!(
                    failed.kind(),
                    // Windows says the last.
                    ErrorKind::BrokenPipe
                        | ErrorKind::ConnectionReset
                        | ErrorKind::ConnectionAborted
                ),
                "{failed}"
            );
        });
    }

    #[test]
    fn an_exchange_hears_its_peer_and_nobody_else_and_its_socket_is_kept() {
        run(async {
            let dialer = UdpDialer::default();
            let other = UdpSocket::bind(ANY).unwrap();
            let mut ports = Vec::new();
            for _ in 0..2 {
                let peer = UdpSocket::bind(ANY).unwrap();
                let to = peer.local_addr().unwrap();
                let exchange = dialer.open(to).await.unwrap();
                exchange.send(b"query", to).await.unwrap();
                let mut query = [0; 8];
                let (n, from) = peer.recv_from(&mut query).unwrap();
                assert_eq!(&query[..n], b"query");
                other.send_to(b"forged", from).unwrap();
                peer.send_to(b"answer", from).unwrap();
                assert_eq!(exchange.recv().await.unwrap(), (b"answer".to_vec(), to));
                ports.push(from.port());
            }
            // The second used the first's socket; two at once do not share.
            assert_eq!(ports[0], ports[1]);
            let _one = dialer.open(ANY).await.unwrap();
            let _two = dialer.open(ANY).await.unwrap();
            assert_eq!(dialer.places.available_permits(), MAX_EXCHANGES - 2);
            assert!(lock(&dialer.idle).is_empty());
        });
    }

    #[test]
    fn a_host_that_is_no_address_is_not_dialed() {
        run(async {
            let refused = Tcp::default().dial("origin.test", 80).await;
            assert_eq!(refused.err().unwrap().kind(), ErrorKind::InvalidInput);
        });
    }
}
