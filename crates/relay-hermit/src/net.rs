//! relay-core's I/O traits over the sockets of Hermit's own stack.
//!
//! tokio's `net` does not compile for Hermit, so readiness comes from a
//! reactor of the relay's own on mio: one thread waits for events, with no
//! timeout, and wakes the task each is for. Every deadline is tokio's. It
//! rests on the kernel's `poll` and event descriptor, whose lost wake-ups the
//! carried fork fixes, and connecting on its `connect`, which waits for
//! nothing since v0.13.2-bw.3 (pins.toml).
//!
//! The kernel blocks in calls that Linux does not, whatever the socket's
//! mode. A TCP connection the peer has not closed is closed on a thread of
//! its own ([`TcpStream`]'s drop); a UDP socket is read only after an event,
//! and written less than its queue holds ([`Udp`]).

use std::collections::HashMap;
use std::future::poll_fn;
use std::io::{self, Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker, ready};
use std::time::{Duration, Instant};

use mio::event::Source;
use mio::{Events, Interest, Registry, Token};
use relay_core::io::{BoxFuture, BoxStream, DatagramDialer, Datagrams, Dialer, Listener};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The most TCP connections the relay has opened at once, those still
/// connecting or closing included: each holds 128 KiB of the kernel's
/// buffers. Past it, a connection waits for its turn. One that is not
/// answered holds its place until its dialer gives it up, no longer.
const MAX_DIALED: usize = 256;

/// The most UDP exchanges at once: each holds 128 KiB of the kernel's
/// buffers. Past it, one waits for its turn.
const MAX_EXCHANGES: usize = 64;

/// The stack of a thread that only closes.
const SMALL_STACK: usize = 64 * 1024;

/// How long a closed connection's peer may go on sending before the relay
/// stops reading what it sends.
const LINGER: Duration = Duration::from_mins(1);

/// How many times in a row an event may prove false before the wait for the
/// next is a [`REST`] instead.
const FALSE_EVENTS: u8 = 3;

/// See [`FALSE_EVENTS`].
const REST: Duration = Duration::from_millis(1);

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
        tokio::time::sleep(Duration::from_millis(10)).await;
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

/// Which way an operation goes.
#[derive(Clone, Copy, Debug)]
pub enum Direction {
    /// Reading, receiving, accepting.
    Read,
    /// Writing.
    Write,
}

/// One direction of a watched socket.
#[derive(Default)]
struct Side {
    /// Whether an operation may succeed: no event since the last that would
    /// have blocked means it would block again.
    ready: bool,
    /// Whether `ready` comes from an event that no operation has tested.
    fresh: bool,
    /// How many events in a row were false.
    misses: u8,
    /// Whether a rest is under way, which ends with the side ready.
    resting: bool,
    waker: Option<Waker>,
}

/// A watched socket's two directions.
#[derive(Default)]
struct Sides {
    read: Mutex<Side>,
    write: Mutex<Side>,
}

impl Sides {
    fn side(&self, direction: Direction) -> MutexGuard<'_, Side> {
        lock(match direction {
            Direction::Read => &self.read,
            Direction::Write => &self.write,
        })
    }

    /// Marks `direction` ready and wakes its task. An event during a rest
    /// is left to the rest's end.
    fn wake(&self, direction: Direction, rested: bool) {
        let mut side = self.side(direction);
        if side.resting && !rested {
            return;
        }
        side.resting = false;
        side.ready = true;
        side.fresh = true;
        let waker = side.waker.take();
        drop(side);
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// The thread that waits for the sockets' events.
pub struct Reactor {
    registry: Registry,
    watched: Mutex<HashMap<Token, Arc<Sides>>>,
    next: AtomicUsize,
}

impl Reactor {
    /// Starts the thread; `died` is called when it can wait no more.
    ///
    /// # Errors
    ///
    /// Why it cannot start.
    pub fn start(died: impl FnOnce(io::Error) + Send + 'static) -> io::Result<Arc<Self>> {
        let mut poll = mio::Poll::new()?;
        let reactor = Arc::new(Self {
            registry: poll.registry().try_clone()?,
            watched: Mutex::default(),
            next: AtomicUsize::new(0),
        });
        let shared = Arc::clone(&reactor);
        std::thread::Builder::new()
            .name("reactor".to_owned())
            .spawn(move || {
                let mut events = Events::with_capacity(256);
                loop {
                    match poll.poll(&mut events, None) {
                        Ok(()) => shared.dispatch(&events),
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(e) => return died(e),
                    }
                }
            })?;
        Ok(reactor)
    }

    fn dispatch(&self, events: &Events) {
        for event in events {
            let Some(sides) = lock(&self.watched).get(&event.token()).cloned() else {
                continue;
            };
            // An error wakes both: whichever operation runs next reports it.
            if event.is_readable() || event.is_read_closed() || event.is_error() {
                sides.wake(Direction::Read, false);
            }
            if event.is_writable() || event.is_write_closed() || event.is_error() {
                sides.wake(Direction::Write, false);
            }
        }
    }
}

/// A socket whose readiness the reactor tells. Its operations are run by
/// [`Watched::io`], each direction by one task at a time.
pub struct Watched<S: Source> {
    /// The socket, until it is taken back to be closed.
    socket: Mutex<Option<S>>,
    token: Token,
    interest: Interest,
    sides: Arc<Sides>,
    reactor: Arc<Reactor>,
}

impl<S: Source> Watched<S> {
    /// `socket`, watched by `reactor` for `interest`, and taken to be ready
    /// until an operation says otherwise.
    ///
    /// # Errors
    ///
    /// Why the reactor cannot watch it.
    pub fn new(socket: S, interest: Interest, reactor: &Arc<Reactor>) -> io::Result<Self> {
        Self::starting(true, socket, interest, reactor)
    }

    /// As [`Watched::new`], but not ready until an event says so.
    ///
    /// # Errors
    ///
    /// Why the reactor cannot watch it.
    fn waiting(socket: S, interest: Interest, reactor: &Arc<Reactor>) -> io::Result<Self> {
        Self::starting(false, socket, interest, reactor)
    }

    fn starting(
        ready: bool,
        mut socket: S,
        interest: Interest,
        reactor: &Arc<Reactor>,
    ) -> io::Result<Self> {
        let token = Token(reactor.next.fetch_add(1, Ordering::Relaxed));
        let sides = Arc::new(Sides::default());
        // Before the reactor knows the socket: an event may come at once.
        sides.side(Direction::Read).ready = ready;
        sides.side(Direction::Write).ready = ready;
        lock(&reactor.watched).insert(token, Arc::clone(&sides));
        // Built first, so that a failure to register drops it, and with it
        // its place in the reactor's map.
        let watched = Self {
            socket: Mutex::new(None),
            token,
            interest,
            sides,
            reactor: Arc::clone(reactor),
        };
        reactor.registry.register(&mut socket, token, interest)?;
        *lock(&watched.socket) = Some(socket);
        Ok(watched)
    }

    /// Runs `op` on the socket now, whatever its readiness.
    ///
    /// # Errors
    ///
    /// `op`'s own.
    pub fn now<R>(&self, op: impl FnOnce(&S) -> io::Result<R>) -> io::Result<R> {
        match &*lock(&self.socket) {
            Some(socket) => op(socket),
            None => Err(io::ErrorKind::NotConnected.into()),
        }
    }

    /// Runs `op` until it does not block, waiting for an event of
    /// `direction` each time it would.
    ///
    /// # Errors
    ///
    /// `op`'s own.
    pub async fn io<R>(
        &self,
        direction: Direction,
        mut op: impl FnMut(&S) -> io::Result<R>,
    ) -> io::Result<R> {
        poll_fn(|cx| self.poll_io(cx, direction, &mut op)).await
    }

    fn poll_io<R>(
        &self,
        cx: &mut Context<'_>,
        direction: Direction,
        mut op: impl FnMut(&S) -> io::Result<R>,
    ) -> Poll<io::Result<R>> {
        loop {
            let fresh = ready!(self.poll_ready(cx, direction));
            match self.now(&mut op) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                // mio stops watching a socket on which Hermit reports a
                // hang-up, which it does when the peer alone has finished,
                // and then cannot watch it again after an operation that
                // would block: it is watched anew.
                Err(e) if e.kind() == io::ErrorKind::NotFound => self.watch_again()?,
                done => {
                    let mut side = self.sides.side(direction);
                    side.ready = true;
                    side.misses = 0;
                    return Poll::Ready(done);
                }
            }
            if fresh {
                self.missed(direction);
            }
        }
    }

    /// Waits until `direction` is ready, and takes that readiness: whether
    /// it comes from an event no operation has tested.
    fn poll_ready(&self, cx: &mut Context<'_>, direction: Direction) -> Poll<bool> {
        let mut side = self.sides.side(direction);
        if side.ready {
            side.ready = false;
            return Poll::Ready(std::mem::take(&mut side.fresh));
        }
        side.waker = Some(cx.waker().clone());
        Poll::Pending
    }

    /// Counts a false event, and rests after a run of them: once a peer has
    /// finished sending, the kernel says at every wait that the connection
    /// can be written, though its buffer is full, and the relay would spin.
    fn missed(&self, direction: Direction) {
        let mut side = self.sides.side(direction);
        side.misses = side.misses.saturating_add(1);
        if side.misses < FALSE_EVENTS || side.resting {
            return;
        }
        side.resting = true;
        side.ready = false;
        let sides = Arc::clone(&self.sides);
        tokio::spawn(async move {
            tokio::time::sleep(REST).await;
            sides.wake(direction, true);
        });
    }

    /// Asks for the next event of a socket whose operations do not say that
    /// they would block.
    fn watch_again(&self) -> io::Result<()> {
        let mut socket = lock(&self.socket);
        let Some(socket) = socket.as_mut() else {
            return Err(io::ErrorKind::NotConnected.into());
        };
        let registry = &self.reactor.registry;
        match registry.reregister(socket, self.token, self.interest) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // mio's own record of it goes first, or it refuses.
                let _ = registry.deregister(socket);
                registry.register(socket, self.token, self.interest)
            }
            done => done,
        }
    }

    /// The socket, no longer watched, for its owner to close.
    fn take(&mut self) -> Option<S> {
        lock(&self.reactor.watched).remove(&self.token);
        let mut socket = lock(&self.socket).take()?;
        // One mio has stopped watching already is not an error here.
        let _ = self.reactor.registry.deregister(&mut socket);
        Some(socket)
    }
}

impl<S: Source> Drop for Watched<S> {
    fn drop(&mut self) {
        drop(self.take());
    }
}

/// Runs `close` on a small thread of its own. With no thread to be had it
/// does not run, and what it holds is dropped here.
fn aside(close: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(close);
}

/// Closes `stream` once its peer has finished too: reading what the peer
/// still sends, since a full buffer would keep its end from ever arriving.
/// The shutdown ends an attempt to connect that nobody has answered, and
/// there is then nothing to read.
fn finish(stream: &std::net::TcpStream) {
    let _ = stream.shutdown(Shutdown::Write);
    let _ = stream.set_nonblocking(false);
    let started = Instant::now();
    let mut unread = [0; 4096];
    while started.elapsed() < LINGER {
        match (&mut &*stream).read(&mut unread) {
            Ok(n) if n > 0 => {}
            _ => return,
        }
    }
}

/// A TCP connection of the kernel's stack.
pub struct TcpStream {
    socket: Watched<mio::net::TcpStream>,
    /// Whether the relay has finished sending.
    finished: bool,
    /// Its place among the [`MAX_DIALED`], held until it is closed.
    place: Option<OwnedSemaphorePermit>,
    /// Its count among the [`OPEN`], held as long. Gone once it is dropped.
    open: Option<Counted>,
}

impl TcpStream {
    /// What the reactor watches a connection for.
    const INTEREST: Interest = Interest::READABLE.add(Interest::WRITABLE);

    fn new(socket: Watched<mio::net::TcpStream>, place: Option<OwnedSemaphorePermit>) -> Self {
        // `false` turns Nagle's algorithm off: Hermit gives the option's
        // value to smoltcp's `set_nagle_enabled` as it is, so it means the
        // opposite of what it means elsewhere. One that cannot take it is
        // already broken, and fails on its own.
        let _ = socket.now(|socket| socket.set_nodelay(cfg!(not(target_os = "hermit"))));
        Self {
            socket,
            finished: false,
            place,
            open: Some(Counted::new()),
        }
    }
}

impl Drop for TcpStream {
    fn drop(&mut self) {
        let held = (self.place.take(), self.open.take());
        if let Some(socket) = self.socket.take() {
            aside(move || {
                let stream = std::net::TcpStream::from(socket);
                finish(&stream);
                drop(stream);
                drop(held);
            });
        }
    }
}

impl AsyncRead for TcpStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let into = buf.initialize_unfilled();
        if into.is_empty() {
            return Poll::Ready(Ok(()));
        }
        let read = |socket: &mio::net::TcpStream| (&mut &*socket).read(into);
        let n = ready!(self.socket.poll_io(cx, Direction::Read, read))?;
        // Hermit reads a connection its peer reset as one that ended. Such a
        // connection is closed on both sides, which only a refused shutdown
        // tells; one that ended is still open on the relay's, until the
        // relay finishes too. The shutdown itself changes nothing here.
        if n == 0
            && !self.finished
            && self
                .socket
                .now(|socket| socket.shutdown(Shutdown::Read))
                .is_err_and(|e| e.kind() == io::ErrorKind::NotConnected)
        {
            return Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()));
        }
        buf.advance(n);
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for TcpStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let write = |socket: &mio::net::TcpStream| (&mut &*socket).write(bytes);
        self.socket.poll_io(cx, Direction::Write, write)
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.finished = true;
        match self.socket.now(|socket| socket.shutdown(Shutdown::Write)) {
            // The peer is gone already: there is nothing left to finish.
            Err(e) if e.kind() == io::ErrorKind::NotConnected => Poll::Ready(Ok(())),
            done => Poll::Ready(done),
        }
    }
}

/// A listening TCP socket: the claim's.
pub struct Accepting(Watched<mio::net::TcpListener>);

/// Binds `addr` for TCP.
///
/// # Errors
///
/// Why the port cannot be bound.
pub fn listen(addr: SocketAddr, reactor: &Arc<Reactor>) -> io::Result<Accepting> {
    let socket = mio::net::TcpListener::bind(addr)?;
    Watched::new(socket, Interest::READABLE, reactor).map(Accepting)
}

impl Listener for Accepting {
    fn accept(&self) -> BoxFuture<'_, io::Result<BoxStream>> {
        Box::pin(async move {
            let (socket, _) = self
                .0
                .io(Direction::Read, mio::net::TcpListener::accept)
                .await?;
            let socket = Watched::new(socket, TcpStream::INTEREST, &self.0.reactor)?;
            Ok(Box::new(TcpStream::new(socket, None)) as BoxStream)
        })
    }
}

impl Drop for Accepting {
    fn drop(&mut self) {
        let Some(socket) = self.0.take() else { return };
        // Closed when this returns (CLAIM-47), but for a connection that
        // began and was never accepted, which can hold the kernel's close.
        let (closed, wait) = std::sync::mpsc::channel::<()>();
        aside(move || {
            drop(socket);
            drop(closed);
        });
        let _ = wait.recv_timeout(Duration::from_millis(100));
    }
}

/// Opens TCP connections through the kernel.
pub struct Tcp {
    reactor: Arc<Reactor>,
    places: Arc<Semaphore>,
}

impl Tcp {
    /// A dialer whose connections `reactor` watches.
    #[must_use]
    pub fn new(reactor: &Arc<Reactor>) -> Self {
        Self {
            reactor: Arc::clone(reactor),
            places: Arc::new(Semaphore::new(MAX_DIALED)),
        }
    }
}

/// Begins to connect to `to`, and waits for nothing.
fn connect(to: SocketAddr) -> io::Result<mio::net::TcpStream> {
    /// Hermit's error for a local port it could not use: it counts its
    /// ephemeral ports up from 49152 and past 65535, to 0.
    const EIO: i32 = 5;
    match mio::net::TcpStream::connect(to) {
        Err(e) if e.raw_os_error() == Some(EIO) => mio::net::TcpStream::connect(to),
        done => done,
    }
}

/// How the attempt to connect `socket` ended, asked after an event: would
/// block when it has not.
#[cfg(not(target_os = "hermit"))]
fn connected(socket: &mio::net::TcpStream) -> io::Result<()> {
    if let Some(e) = socket.take_error()? {
        return Err(e);
    }
    match socket.peer_addr() {
        Err(e) if e.kind() == io::ErrorKind::NotConnected => Err(io::ErrorKind::WouldBlock.into()),
        done => done.map(|_| ()),
    }
}

/// How the attempt to connect `socket` ended, asked after an event, which
/// Hermit gives only once it has. It has no `SO_ERROR`: a socket whose peer
/// refused, or reset the connection since, has no peer any more, and that is
/// all it tells.
#[cfg(target_os = "hermit")]
fn connected(socket: &mio::net::TcpStream) -> io::Result<()> {
    match socket.peer_addr() {
        Ok(_) => Ok(()),
        Err(_) => Err(io::ErrorKind::ConnectionRefused.into()),
    }
}

impl Dialer for Tcp {
    /// `host` is an address: relay-core resolves every name.
    ///
    /// The kernel tries an address that never answers for ever, so what ends
    /// that attempt is the caller's drop of this future, at its deadline: the
    /// stream goes with it, and its place comes back.
    fn dial<'a>(&'a self, host: &'a str, port: u16) -> BoxFuture<'a, io::Result<BoxStream>> {
        Box::pin(async move {
            let host: IpAddr = host
                .parse()
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "not an address"))?;
            let place = Arc::clone(&self.places)
                .acquire_owned()
                .await
                .map_err(io::Error::other)?;
            let socket = connect(SocketAddr::new(host, port))?;
            let socket = Watched::waiting(socket, TcpStream::INTEREST, &self.reactor)?;
            let stream = TcpStream::new(socket, Some(place));
            stream.socket.io(Direction::Write, connected).await?;
            Ok(Box::new(stream) as BoxStream)
        })
    }
}

/// A UDP socket for an exchange with one peer.
///
/// The kernel's send blocks its caller while the socket's queue is full,
/// which it stays while nobody answers for the peer's address. The queue
/// holds four datagrams, and an exchange sends one, its query.
struct Udp {
    socket: Watched<mio::net::UdpSocket>,
    peer: SocketAddr,
    /// Its place among the [`MAX_EXCHANGES`].
    _place: OwnedSemaphorePermit,
}

impl Datagrams for Udp {
    /// Receives once per event: the kernel's `recvfrom` blocks an empty
    /// socket's caller, whatever its mode. For the same reason the peer is
    /// told apart here, and the socket is not connected to it: on a
    /// connected one the call goes on waiting when another sender's datagram
    /// arrives.
    fn recv(&self) -> BoxFuture<'_, io::Result<(Vec<u8>, SocketAddr)>> {
        Box::pin(async move {
            let mut buf = vec![0; 65_535];
            loop {
                poll_fn(|cx| self.socket.poll_ready(cx, Direction::Read)).await;
                let received = self.socket.now(|socket| socket.recv_from(&mut buf));
                self.socket.watch_again()?;
                match received {
                    Ok((n, from)) if from == self.peer => {
                        buf.truncate(n);
                        return Ok((buf, from));
                    }
                    Err(e) if e.kind() != io::ErrorKind::WouldBlock => return Err(e),
                    _ => {}
                }
            }
        })
    }

    fn send<'a>(&'a self, bytes: &'a [u8], to: SocketAddr) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            self.socket
                .now(|socket| socket.send_to(bytes, to))
                .map(|_| ())
        })
    }
}

/// Opens a UDP socket per exchange.
pub struct UdpDialer {
    reactor: Arc<Reactor>,
    places: Arc<Semaphore>,
}

impl UdpDialer {
    /// A dialer whose sockets `reactor` watches.
    #[must_use]
    pub fn new(reactor: &Arc<Reactor>) -> Self {
        Self {
            reactor: Arc::clone(reactor),
            places: Arc::new(Semaphore::new(MAX_EXCHANGES)),
        }
    }
}

/// Binds a UDP socket to a port of the relay's choosing, drawn at random so
/// that nobody off the path can guess where an answer goes: Hermit gives a
/// socket bound to port 0 none.
fn bind_udp() -> io::Result<mio::net::UdpSocket> {
    /// The first of the ephemeral ports (RFC 6335).
    const EPHEMERAL: u16 = 49_152;
    let mut tries = 0;
    loop {
        let drawn = relay_core::start::random().map_err(io::Error::other)?;
        let port = EPHEMERAL | u16::from_be_bytes(drawn);
        tries += 1;
        match mio::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port).into()) {
            Err(e) if e.kind() == io::ErrorKind::AddrInUse && tries < 16 => {}
            done => return done,
        }
    }
}

impl DatagramDialer for UdpDialer {
    fn open(&self, to: SocketAddr) -> BoxFuture<'_, io::Result<Box<dyn Datagrams>>> {
        Box::pin(async move {
            let place = Arc::clone(&self.places)
                .acquire_owned()
                .await
                .map_err(io::Error::other)?;
            // Read only after an event (Udp::recv).
            let socket = Watched::waiting(bind_udp()?, Interest::READABLE, &self.reactor)?;
            Ok(Box::new(Udp {
                socket,
                peer: to,
                _place: place,
            }) as Box<dyn Datagrams>)
        })
    }
}

/// On the host's sockets, through the same mio: what Hermit alone does (the
/// blocking calls, its errors) is held by the conformance suites.
#[cfg(test)]
mod tests {
    use std::io::ErrorKind;
    use std::net::TcpListener;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    fn on_reactor<F: Future>(test: impl FnOnce(Arc<Reactor>) -> F) -> F::Output {
        let reactor = Reactor::start(|e| panic!("the reactor died: {e}")).unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(20), test(reactor))
                    .await
                    .unwrap()
            })
    }

    const ANY: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

    /// A listener of the relay's, and where it listens.
    fn listening(reactor: &Arc<Reactor>) -> (Accepting, SocketAddr) {
        let listener = listen(ANY, reactor).unwrap();
        let at = listener.0.now(mio::net::TcpListener::local_addr).unwrap();
        (listener, at)
    }

    /// Both ways at once and past every buffer, so that each direction waits
    /// for events many times over.
    #[test]
    fn a_dialed_and_an_accepted_stream_carry_more_than_the_buffers_hold() {
        const BYTES: usize = 8 << 20;
        on_reactor(async |reactor| {
            let (listener, at) = listening(&reactor);
            tokio::spawn(async move {
                let (mut from, mut to) = tokio::io::split(listener.accept().await.unwrap());
                tokio::io::copy(&mut from, &mut to).await.unwrap();
                to.shutdown().await.unwrap();
            });
            let stream = Tcp::new(&reactor)
                .dial("127.0.0.1", at.port())
                .await
                .unwrap();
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
        on_reactor(async |reactor| {
            let (listener, at) = listening(&reactor);
            drop(listener);
            let refused = Tcp::new(&reactor).dial("127.0.0.1", at.port()).await;
            assert_eq!(refused.err().unwrap().kind(), ErrorKind::ConnectionRefused);
        });
    }

    /// The review's f1: an attempt that nobody answers holds its place until
    /// the dialer's caller gives it up, and not for the relay's life. A full
    /// queue of a listener that accepts nothing makes Linux drop what comes
    /// next, as a firewall would.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_unanswered_dial_gives_its_place_back() {
        on_reactor(async |reactor| {
            let full = TcpListener::bind(ANY).unwrap();
            let at = full.local_addr().unwrap();
            let brief = Duration::from_millis(100);
            let mut queued = Vec::new();
            while let Ok(stream) = std::net::TcpStream::connect_timeout(&at, brief) {
                queued.push(stream);
            }

            let tcp = Tcp::new(&reactor);
            let dial = tcp.dial("127.0.0.1", at.port());
            assert!(tokio::time::timeout(brief, dial).await.is_err());
            settle(Duration::from_secs(10)).await;
            assert_eq!(tcp.places.available_permits(), MAX_DIALED);
        });
    }

    /// A stream of `tcp`'s and the peer's end of it.
    async fn dialed(tcp: &Tcp) -> (BoxStream, std::net::TcpStream) {
        let origin = TcpListener::bind(ANY).unwrap();
        let port = origin.local_addr().unwrap().port();
        let stream = tcp.dial("127.0.0.1", port).await.unwrap();
        (stream, origin.accept().unwrap().0)
    }

    /// The relay's end is dropped with the peer still sending: what it wrote
    /// arrives, then its end, and the peer gets all of its own out. Its place
    /// comes back only once the connection is closed.
    #[test]
    fn a_dropped_stream_finishes_and_drains_its_peer() {
        on_reactor(async |reactor| {
            let tcp = Tcp::new(&reactor);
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
        on_reactor(async |reactor| {
            let (mut stream, peer) = dialed(&Tcp::new(&reactor)).await;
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
    fn a_datagram_exchange_hears_its_peer_and_nobody_else() {
        on_reactor(async |reactor| {
            let peer = std::net::UdpSocket::bind(ANY).unwrap();
            let other = std::net::UdpSocket::bind(ANY).unwrap();
            let to = peer.local_addr().unwrap();
            let dialer = UdpDialer::new(&reactor);
            let exchange = dialer.open(to).await.unwrap();
            assert_eq!(dialer.places.available_permits(), MAX_EXCHANGES - 1);
            for round in [b"one", b"two"] {
                exchange.send(round, to).await.unwrap();
                let mut query = [0; 8];
                let (n, from) = peer.recv_from(&mut query).unwrap();
                assert_eq!(&query[..n], round);
                other.send_to(b"forged", from).unwrap();
                peer.send_to(b"answer", from).unwrap();
                assert_eq!(
                    exchange.recv().await.unwrap(),
                    (b"answer".to_vec(), peer.local_addr().unwrap())
                );
            }
        });
    }

    /// The events a half-closed connection has on Hermit: always writable,
    /// and never able to write.
    #[test]
    fn false_events_do_not_spin() {
        on_reactor(async |reactor| {
            let (listener, at) = listening(&reactor);
            let _peer = std::net::TcpStream::connect(at).unwrap();
            let socket = &listener.0;
            let accepted = socket.io(Direction::Read, mio::net::TcpListener::accept);
            accepted.await.unwrap();

            let mut tries = 0;
            let blocked = socket.io(Direction::Read, |_| -> io::Result<()> {
                tries += 1;
                // The next event, which is no truer than this one.
                socket.sides.wake(Direction::Read, false);
                Err(ErrorKind::WouldBlock.into())
            });
            let waited = tokio::time::timeout(Duration::from_millis(100), blocked).await;
            assert!(waited.is_err());
            assert!((5..=110).contains(&tries), "{tries} tries in 100 ms");
        });
    }

    #[test]
    fn a_host_that_is_no_address_is_not_dialed() {
        on_reactor(async |reactor| {
            let refused = Tcp::new(&reactor).dial("origin.test", 80).await;
            assert_eq!(refused.err().unwrap().kind(), ErrorKind::InvalidInput);
        });
    }
}
