//! The frame path (host mode, and the unikernel's frames): the relay's own
//! TCP/IP stack on a frame link (`relay-guest-api` GUEST-3 to GUEST-7).
//!
//! A [`Link`] reads the link's Ethernet frames from the first moment, and
//! drops them until the claim. At the claim ([`Link::claim`]) it takes the
//! build link's addresses and serves, on the frame link alone:
//!
//! - ARP for the relay's address, and for no other (GUEST-3), with a
//!   gratuitous ARP reply, broadcast, every 500 ms for the first 60 s
//!   (GUEST-5);
//! - TCP to any address and any port (GUEST-6), on smoltcp, each connection
//!   handed, once established, to the service its destination port selects:
//!   443 TLS interception, 8300 the control plane, 53 DNS over TCP, every
//!   other port the HTTP proxy;
//! - UDP on port 53 of the relay's address, and the lease on port 67
//!   (GUEST-7), as [`Datagrams`];
//! - ICMP as smoltcp answers it by default (echo).
//!
//! Every other frame is dropped. The build environment's MAC address is the
//! source of the first frame read, and until then frames go to the
//! broadcast address (GUEST-4). The relay's MAC is [`MAC`], its IP MTU
//! [`MTU`], IPv4 only.
//!
//! The stack's resources are bounded: at most [`CONNECTIONS`] TCP
//! connections, each with [`BUFFER`] bytes each way; a SYN past the bound is
//! answered with a RST. A frame the link cannot take for the moment is the
//! link's to drop ([`Frames::send`]); any other failure of the link ends the
//! future [`Link::new`] returns, with its error.

use std::collections::VecDeque;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{self, ChecksumCapabilities, Device, DeviceCapabilities, Medium};
use smoltcp::socket::tcp;
use smoltcp::wire::{
    HardwareAddress, IpAddress, IpCidr, IpEndpoint, IpProtocol, Ipv4Packet, Ipv4Repr, TcpPacket,
    UdpPacket, UdpRepr,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;

use crate::claim::BuildLink;
use crate::io::{BoxFuture, BoxStream, Datagrams, Frames, Listener};
use crate::log::{Level, Log};

/// The relay's MAC address on a frame link, the Go relay's.
pub const MAC: [u8; 6] = [0x02, 0xbd, 0x00, 0x00, 0x00, 0x01];
/// The broadcast address.
const BROADCAST: [u8; 6] = [0xff; 6];
/// The IP MTU.
pub const MTU: usize = 1500;
/// The most TCP connections the stack holds at once, closing ones among
/// them.
pub const CONNECTIONS: usize = 256;
/// Each TCP connection's buffer, each way.
pub const BUFFER: usize = 64 * 1024;
/// How often the relay announces its address after the claim (GUEST-5).
pub const ANNOUNCE_EVERY: Duration = Duration::from_millis(500);
/// For how long after the claim the relay announces its address.
pub const ANNOUNCE_FOR: Duration = Duration::from_mins(1);
/// How long a connection the relay has closed may wait for its peer's
/// acknowledgements before it is dropped.
const LINGER: Duration = Duration::from_mins(1);
/// The frames read and not yet processed, and the datagrams and
/// connections not yet taken by their server, past which more are dropped.
const INBOX: usize = 1024;
const QUEUE: usize = 64;

const ETHERNET_HEADER: usize = 14;
const ARP: u16 = 0x0806;
const IPV4: u16 = 0x0800;

/// The DNS port, and the lease's.
const DNS: u16 = 53;
const LEASE: u16 = 67;
/// TLS interception's port.
const INTERCEPT: u16 = 443;

/// The service a TCP connection is handed to, by its destination port
/// alone (GUEST-6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
    /// Every port but the three below: the HTTP proxy.
    Proxy,
    /// Port 443.
    Intercept,
    /// Port 8300.
    Control,
    /// Port 53, DNS over TCP.
    Dns,
}

impl Service {
    /// The service of destination port `port`.
    #[must_use]
    pub fn of(port: u16) -> Self {
        match port {
            INTERCEPT => Self::Intercept,
            crate::control::PORT => Self::Control,
            DNS => Self::Dns,
            _ => Self::Proxy,
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Proxy => 0,
            Self::Intercept => 1,
            Self::Control => 2,
            Self::Dns => 3,
        }
    }
}

/// What a claimed link serves, for the platform's servers to run.
pub struct Ports {
    /// The connections of every port but 443, 8300 and 53.
    pub proxy: Box<dyn Listener>,
    /// Port 443's.
    pub intercept: Box<dyn Listener>,
    /// Port 8300's.
    pub control: Box<dyn Listener>,
    /// Port 53's, over TCP.
    pub dns_tcp: Box<dyn Listener>,
    /// UDP port 53 of the relay's address.
    pub dns: Arc<dyn Datagrams>,
    /// UDP port 67, the lease.
    pub lease: Arc<dyn Datagrams>,
}

/// The device smoltcp reads IP packets from and writes them to: queues the
/// link fills and empties.
#[derive(Default)]
struct Queues {
    rx: VecDeque<Vec<u8>>,
    tx: Vec<Vec<u8>>,
}

struct Rx(Vec<u8>);

impl phy::RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

struct Tx<'a>(&'a mut Vec<Vec<u8>>);

impl phy::TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut packet = vec![0; len];
        let r = f(&mut packet);
        self.0.push(packet);
        r
    }
}

impl Device for Queues {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;

    fn receive(
        &mut self,
        _: smoltcp::time::Instant,
    ) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let packet = self.rx.pop_front()?;
        Some((Rx(packet), Tx(&mut self.tx)))
    }

    fn transmit(&mut self, _: smoltcp::time::Instant) -> Option<Self::TxToken<'_>> {
        Some(Tx(&mut self.tx))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = MTU;
        caps
    }
}

/// One TCP connection the stack holds.
struct Conn {
    handle: SocketHandle,
    service: Service,
    /// Whether it has been handed to its service.
    handed: bool,
    /// Whether a [`Stream`] holds it: it is not removed while one does.
    held: bool,
    /// When its stream let it go.
    released: Option<Instant>,
}

/// The link once claimed.
struct Up {
    link: BuildLink,
    iface: Interface,
    device: Queues,
    sockets: SocketSet<'static>,
    conns: Vec<Conn>,
    accept: [mpsc::Sender<BoxStream>; 4],
    dns: mpsc::Sender<(Vec<u8>, SocketAddr)>,
    lease: mpsc::Sender<(Vec<u8>, SocketAddr)>,
    announce_at: Instant,
    announce_until: Instant,
}

struct State {
    /// Frames read and not yet processed.
    inbox: VecDeque<Vec<u8>>,
    /// Frames to send.
    outbox: Vec<Vec<u8>>,
    /// The build environment's MAC address, once a frame is read.
    peer: Option<[u8; 6]>,
    up: Option<Up>,
    /// Why the link failed, from the reader.
    failed: Option<io::Error>,
}

struct Shared {
    state: Mutex<State>,
    /// Wakes the stack: a frame read, a stream read or written, a datagram
    /// to send.
    wake: Notify,
    /// The stack's clock's zero.
    epoch: Instant,
    log: Arc<dyn Log>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self, at: Instant) -> smoltcp::time::Instant {
        let micros = at.duration_since(self.epoch).as_micros();
        smoltcp::time::Instant::from_micros(i64::try_from(micros).unwrap_or(i64::MAX))
    }
}

/// A frame link and the relay's stack on it.
pub struct Link {
    shared: Arc<Shared>,
}

impl Link {
    /// The stack on `frames`, and the future that runs it: it reads the
    /// link and drops what it reads until [`Link::claim`], and ends only
    /// when the link fails, with that error. It must run on a runtime with
    /// time, where it spawns the link's reader.
    pub fn new(
        frames: Arc<dyn Frames>,
        log: Arc<dyn Log>,
    ) -> (Self, BoxFuture<'static, io::Error>) {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                inbox: VecDeque::new(),
                outbox: Vec::new(),
                peer: None,
                up: None,
                failed: None,
            }),
            wake: Notify::new(),
            epoch: Instant::now(),
            log,
        });
        let running = Box::pin(run(Arc::clone(&shared), frames));
        (Self { shared }, running)
    }

    /// Takes the build link `link` (CLAIM-39), the stack's random seed read
    /// from the system's random source, and returns what it serves.
    ///
    /// # Errors
    ///
    /// Why it cannot: the link already claimed, or no randomness.
    pub fn claim(&self, link: BuildLink) -> Result<Ports, String> {
        let mut seed = [0; 8];
        graviola::random::fill(&mut seed).map_err(|e| format!("reading randomness: {e:?}"))?;
        self.claim_seeded(link, u64::from_le_bytes(seed))
    }

    fn claim_seeded(&self, link: BuildLink, seed: u64) -> Result<Ports, String> {
        let mut state = self.shared.lock();
        if state.up.is_some() {
            return Err("the frame link is already claimed".to_owned());
        }
        let now = Instant::now();
        let mut device = Queues::default();
        let mut config = Config::new(HardwareAddress::Ip);
        config.random_seed = seed;
        let mut iface = Interface::new(config, &mut device, self.shared.now(now));
        iface.update_ip_addrs(|addrs| {
            let _ = addrs.push(IpCidr::new(IpAddress::Ipv4(link.relay), link.len));
        });
        // Any destination address is the stack's own (GUEST-6): a default
        // route through the relay's address, with AnyIP.
        iface
            .routes_mut()
            .add_default_ipv4_route(link.relay)
            .map_err(|e| format!("the frame link's route: {e:?}"))?;
        iface.set_any_ip(true);
        let channel = || mpsc::channel::<BoxStream>(QUEUE);
        let (proxy, intercept, control, dns_tcp) = (channel(), channel(), channel(), channel());
        let (dns, dns_rx) = mpsc::channel(QUEUE);
        let (lease, lease_rx) = mpsc::channel(QUEUE);
        state.up = Some(Up {
            link,
            iface,
            device,
            sockets: SocketSet::new(Vec::new()),
            conns: Vec::new(),
            accept: [proxy.0, intercept.0, control.0, dns_tcp.0],
            dns,
            lease,
            announce_at: now,
            announce_until: now + ANNOUNCE_FOR,
        });
        drop(state);
        self.shared.wake.notify_one();
        let udp = |port, rx| -> Arc<dyn Datagrams> {
            Arc::new(Udp {
                shared: Arc::clone(&self.shared),
                port,
                rx: tokio::sync::Mutex::new(rx),
            })
        };
        Ok(Ports {
            proxy: Box::new(Accepting(tokio::sync::Mutex::new(proxy.1))),
            intercept: Box::new(Accepting(tokio::sync::Mutex::new(intercept.1))),
            control: Box::new(Accepting(tokio::sync::Mutex::new(control.1))),
            dns_tcp: Box::new(Accepting(tokio::sync::Mutex::new(dns_tcp.1))),
            dns: udp(DNS, dns_rx),
            lease: udp(LEASE, lease_rx),
        })
    }
}

/// Reads the link into the inbox until it fails, then reports why.
async fn read(shared: Arc<Shared>, frames: Arc<dyn Frames>) {
    loop {
        let read = frames.recv().await;
        let mut state = shared.lock();
        match read {
            Ok(frame) => {
                if state.inbox.len() < INBOX {
                    state.inbox.push_back(frame);
                }
            }
            Err(e) => {
                state.failed = Some(e);
                drop(state);
                shared.wake.notify_one();
                return;
            }
        }
        drop(state);
        shared.wake.notify_one();
    }
}

/// Runs the stack until the link fails.
async fn run(shared: Arc<Shared>, frames: Arc<dyn Frames>) -> io::Error {
    tokio::spawn(read(Arc::clone(&shared), Arc::clone(&frames)));
    loop {
        let now = Instant::now();
        let mut unwanted = Vec::new();
        let (out, delay) = {
            let mut state = shared.lock();
            if let Some(e) = state.failed.take() {
                return e;
            }
            step(&shared, &mut state, now, &mut unwanted)
        };
        // Dropped with the lock released, since a stream's drop takes it.
        drop(unwanted);
        for frame in out {
            if let Err(e) = frames.send(&frame).await {
                return e;
            }
        }
        match delay {
            Some(delay) => {
                let _ = tokio::time::timeout(delay, shared.wake.notified()).await;
            }
            None => shared.wake.notified().await,
        }
    }
}

/// One turn of the stack at `now`: what it read is processed, the stack
/// polled, new connections handed out and closed ones removed. The frames
/// to send, and how long until the next turn is due.
fn step(
    shared: &Arc<Shared>,
    state: &mut State,
    now: Instant,
    unwanted: &mut Vec<BoxStream>,
) -> (Vec<Vec<u8>>, Option<Duration>) {
    let at = shared.now(now);
    // Before what is read, which may add a listening socket to be used.
    if let Some(up) = state.up.as_mut() {
        sweep(up, now);
    }
    let inbox: Vec<Vec<u8>> = state.inbox.drain(..).collect();
    for frame in inbox {
        receive(shared, state, &frame);
    }
    let peer = state.peer.unwrap_or(BROADCAST);
    let mut delay = None;
    if let Some(up) = state.up.as_mut() {
        up.iface.poll(at, &mut up.device, &mut up.sockets);
        hand_out(up, shared, unwanted);
        up.iface.poll(at, &mut up.device, &mut up.sockets);
        for packet in up.device.tx.drain(..) {
            state.outbox.push(ethernet(peer, IPV4, &packet));
        }
        if now < up.announce_until {
            if now >= up.announce_at {
                state.outbox.push(announcement(up.link.relay));
                up.announce_at += ANNOUNCE_EVERY;
            }
            delay = Some(up.announce_at.saturating_duration_since(now));
        }
        // The next connection to stop lingering.
        if let Some(released) = up.conns.iter().filter_map(|c| c.released).min() {
            let linger = (released + LINGER).saturating_duration_since(now);
            delay = Some(delay.map_or(linger, |d: Duration| d.min(linger)));
        }
        if let Some(poll) = up.iface.poll_delay(at, &up.sockets) {
            let poll = Duration::from_micros(poll.total_micros());
            delay = Some(delay.map_or(poll, |d: Duration| d.min(poll)));
        }
    }
    (std::mem::take(&mut state.outbox), delay)
}

/// Processes one frame read from the link.
fn receive(shared: &Shared, state: &mut State, frame: &[u8]) {
    if frame.len() < ETHERNET_HEADER {
        return;
    }
    let (dst, src) = (&frame[..6], &frame[6..12]);
    if state.peer.is_none() {
        let mut mac = [0; 6];
        mac.copy_from_slice(src);
        state.peer = Some(mac);
        shared.log.event(
            Level::Info,
            &format!("build environment MAC {}", mac_text(mac)),
        );
    }
    let Some(up) = state.up.as_mut() else {
        // Before the claim, nothing is answered.
        return;
    };
    if dst != MAC && dst != BROADCAST {
        return;
    }
    let payload = &frame[ETHERNET_HEADER..];
    match u16::from_be_bytes([frame[12], frame[13]]) {
        ARP => {
            if let Some(reply) = arp_reply(payload, up.link.relay) {
                state.outbox.push(reply);
            }
        }
        IPV4 => ipv4(up, payload),
        _ => {}
    }
}

/// The reply to an ARP request for `relay` (GUEST-3), or none.
fn arp_reply(arp: &[u8], relay: Ipv4Addr) -> Option<Vec<u8>> {
    let arp = arp.get(..28)?;
    // Ethernet and IPv4, their lengths, a request, for the relay.
    if arp[..8] != [0, 1, 8, 0, 6, 4, 0, 1] || arp[24..28] != relay.octets() {
        return None;
    }
    let (sha, spa) = (&arp[8..14], &arp[14..18]);
    let mut to = [0; 6];
    to.copy_from_slice(sha);
    let mut reply = vec![0, 1, 8, 0, 6, 4, 0, 2];
    reply.extend_from_slice(&MAC);
    reply.extend_from_slice(&relay.octets());
    reply.extend_from_slice(sha);
    reply.extend_from_slice(spa);
    Some(ethernet(to, ARP, &reply))
}

/// A gratuitous ARP reply for `relay`, broadcast (GUEST-5).
fn announcement(relay: Ipv4Addr) -> Vec<u8> {
    let mut arp = vec![0, 1, 8, 0, 6, 4, 0, 2];
    arp.extend_from_slice(&MAC);
    arp.extend_from_slice(&relay.octets());
    arp.extend_from_slice(&BROADCAST);
    arp.extend_from_slice(&relay.octets());
    ethernet(BROADCAST, ARP, &arp)
}

/// An Ethernet frame from the relay to `to`.
fn ethernet(to: [u8; 6], ethertype: u16, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(ETHERNET_HEADER + payload.len());
    frame.extend_from_slice(&to);
    frame.extend_from_slice(&MAC);
    frame.extend_from_slice(&ethertype.to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

fn mac_text(mac: [u8; 6]) -> String {
    mac.iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// Processes one IPv4 packet: UDP to port 67, or to port 53 of the relay's
/// address, to its server; TCP and ICMP to the stack; anything else
/// dropped (GUEST-7).
fn ipv4(up: &mut Up, packet: &[u8]) {
    let caps = ChecksumCapabilities::default();
    let Ok(ip) = Ipv4Packet::new_checked(packet) else {
        return;
    };
    let Ok(repr) = Ipv4Repr::parse(&ip, &caps) else {
        return;
    };
    let Some(payload) = ip.payload().get(..repr.payload_len) else {
        return;
    };
    match repr.next_header {
        IpProtocol::Udp => udp(up, &repr, payload),
        IpProtocol::Tcp => {
            tcp_arrival(up, &repr, payload);
            up.device.rx.push_back(packet.to_vec());
        }
        IpProtocol::Icmp => up.device.rx.push_back(packet.to_vec()),
        _ => {}
    }
}

fn udp(up: &Up, ip: &Ipv4Repr, payload: &[u8]) {
    let caps = ChecksumCapabilities::default();
    let Ok(packet) = UdpPacket::new_checked(payload) else {
        return;
    };
    let (src, dst) = (IpAddress::Ipv4(ip.src_addr), IpAddress::Ipv4(ip.dst_addr));
    let Ok(repr) = UdpRepr::parse(&packet, &src, &dst, &caps) else {
        return;
    };
    let from = SocketAddr::V4(SocketAddrV4::new(ip.src_addr, repr.src_port));
    let queue = match repr.dst_port {
        LEASE => &up.lease,
        DNS if ip.dst_addr == up.link.relay => &up.dns,
        _ => return,
    };
    let _ = queue.try_send((packet.payload().to_vec(), from));
}

/// Before a TCP segment reaches the stack: a SYN that no connection holds
/// gets a socket listening on its port, if the bound allows (otherwise the
/// stack answers it with a RST), and one whose 4-tuple a closed connection
/// still holds replaces it.
fn tcp_arrival(up: &mut Up, ip: &Ipv4Repr, payload: &[u8]) {
    let Ok(segment) = TcpPacket::new_checked(payload) else {
        return;
    };
    if !segment.syn() || segment.ack() || segment.rst() {
        return;
    }
    let local = IpEndpoint::new(IpAddress::Ipv4(ip.dst_addr), segment.dst_port());
    let remote = IpEndpoint::new(IpAddress::Ipv4(ip.src_addr), segment.src_port());
    let mut held = None;
    for (i, conn) in up.conns.iter().enumerate() {
        let socket = up.sockets.get::<tcp::Socket>(conn.handle);
        if socket.local_endpoint() == Some(local) && socket.remote_endpoint() == Some(remote) {
            held = Some((i, socket.state()));
        }
    }
    match held {
        Some((i, tcp::State::TimeWait | tcp::State::Closed)) if !up.conns[i].held => {
            let conn = up.conns.swap_remove(i);
            up.sockets.remove(conn.handle);
        }
        Some(_) => return,
        None => {}
    }
    if up.conns.len() >= CONNECTIONS {
        return;
    }
    let mut socket = tcp::Socket::new(
        tcp::SocketBuffer::new(vec![0; BUFFER]),
        tcp::SocketBuffer::new(vec![0; BUFFER]),
    );
    if socket.listen(segment.dst_port()).is_err() {
        return;
    }
    socket.set_nagle_enabled(false);
    let handle = up.sockets.add(socket);
    up.conns.push(Conn {
        handle,
        service: Service::of(segment.dst_port()),
        handed: false,
        held: false,
        released: None,
    });
}

/// Hands each newly established connection to its service, or resets it
/// when the service cannot take it; a stream its service is gone for goes
/// to `unwanted`, to be dropped once the lock is released.
fn hand_out(up: &mut Up, shared: &Arc<Shared>, unwanted: &mut Vec<BoxStream>) {
    for conn in &mut up.conns {
        if conn.handed {
            continue;
        }
        let socket = up.sockets.get_mut::<tcp::Socket>(conn.handle);
        if !matches!(
            socket.state(),
            tcp::State::Established | tcp::State::CloseWait
        ) {
            continue;
        }
        conn.handed = true;
        let accept = &up.accept[conn.service.index()];
        // The stack alone sends on these, so a free slot stays free.
        if accept.capacity() == 0 || accept.is_closed() {
            socket.abort();
            continue;
        }
        conn.held = true;
        let stream = Stream {
            shared: Arc::clone(shared),
            handle: conn.handle,
        };
        if let Err(e) = accept.try_send(Box::new(stream)) {
            conn.held = false;
            socket.abort();
            unwanted.push(e.into_inner());
        }
    }
}

/// Removes the connections no stream holds that are done: closed, in
/// TIME-WAIT or never used, or waiting for the peer's FIN [`LINGER`] after
/// the relay let them go. A peer that still sends after the relay's FIN is
/// not reset before then, so that it reads what the relay sent.
fn sweep(up: &mut Up, now: Instant) {
    let sockets = &mut up.sockets;
    up.conns.retain(|conn| {
        if conn.held {
            return true;
        }
        let lingered = conn.released.is_some_and(|at| now >= at + LINGER);
        let done = match sockets.get::<tcp::Socket>(conn.handle).state() {
            tcp::State::Closed | tcp::State::TimeWait | tcp::State::Listen => true,
            _ => lingered,
        };
        if done {
            sockets.remove(conn.handle);
        }
        !done
    });
}

/// One TCP connection on the frame link, as a byte stream.
struct Stream {
    shared: Arc<Shared>,
    handle: SocketHandle,
}

impl Stream {
    /// Runs `f` on the connection's socket, or answers `NotConnected` when
    /// the link holds it no more.
    fn with<T>(&self, f: impl FnOnce(&mut tcp::Socket<'static>) -> io::Result<T>) -> io::Result<T> {
        let mut state = self.shared.lock();
        let held = state
            .up
            .as_mut()
            .filter(|up| up.conns.iter().any(|c| c.handle == self.handle && c.held));
        match held {
            Some(up) => f(up.sockets.get_mut::<tcp::Socket>(self.handle)),
            None => Err(io::ErrorKind::NotConnected.into()),
        }
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let read = self.with(|socket| {
            if socket.can_recv() {
                let n = socket
                    .recv_slice(buf.initialize_unfilled())
                    .map_err(|e| io::Error::other(format!("{e:?}")))?;
                buf.advance(n);
                Ok(Some(true))
            } else if !socket.may_recv() {
                // The peer's FIN, or a closed connection: the end.
                Ok(Some(false))
            } else {
                socket.register_recv_waker(cx.waker());
                Ok(None)
            }
        });
        match read {
            Ok(Some(true)) => {
                // The window opened.
                self.shared.wake.notify_one();
                Poll::Ready(Ok(()))
            }
            Ok(Some(false)) => Poll::Ready(Ok(())),
            Ok(None) => Poll::Pending,
            Err(e) => Poll::Ready(Err(e)),
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let wrote = self.with(|socket| {
            if socket.can_send() {
                socket
                    .send_slice(bytes)
                    .map(Some)
                    .map_err(|e| io::Error::other(format!("{e:?}")))
            } else if !socket.may_send() {
                Err(io::ErrorKind::BrokenPipe.into())
            } else {
                socket.register_send_waker(cx.waker());
                Ok(None)
            }
        });
        match wrote {
            Ok(Some(n)) => {
                self.shared.wake.notify_one();
                Poll::Ready(Ok(n))
            }
            Ok(None) => Poll::Pending,
            Err(e) => Poll::Ready(Err(e)),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        let closed = self.with(|socket| {
            socket.close();
            Ok(())
        });
        self.shared.wake.notify_one();
        Poll::Ready(closed.or(Ok(())))
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        if let Some(up) = state.up.as_mut()
            && let Some(conn) = up
                .conns
                .iter_mut()
                .find(|c| c.handle == self.handle && c.held)
        {
            conn.held = false;
            conn.released = Some(Instant::now());
            let socket = up.sockets.get_mut::<tcp::Socket>(self.handle);
            socket.set_timeout(Some(smoltcp::time::Duration::from_millis(
                u64::try_from(LINGER.as_millis()).unwrap_or(u64::MAX),
            )));
            socket.close();
        }
        drop(state);
        self.shared.wake.notify_one();
    }
}

/// A service's connections.
struct Accepting(tokio::sync::Mutex<mpsc::Receiver<BoxStream>>);

impl Listener for Accepting {
    fn accept(&self) -> BoxFuture<'_, io::Result<BoxStream>> {
        Box::pin(async move {
            self.0
                .lock()
                .await
                .recv()
                .await
                .ok_or_else(|| io::Error::other("the frame link stopped"))
        })
    }
}

/// A UDP port of the relay's address on the frame link.
struct Udp {
    shared: Arc<Shared>,
    port: u16,
    rx: tokio::sync::Mutex<mpsc::Receiver<(Vec<u8>, SocketAddr)>>,
}

impl Datagrams for Udp {
    fn recv(&self) -> BoxFuture<'_, io::Result<(Vec<u8>, SocketAddr)>> {
        Box::pin(async move {
            self.rx
                .lock()
                .await
                .recv()
                .await
                .ok_or_else(|| io::Error::other("the frame link stopped"))
        })
    }

    fn send<'a>(&'a self, bytes: &'a [u8], to: SocketAddr) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            let SocketAddr::V4(to) = to else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "the frame link is IPv4 only",
                ));
            };
            let mut state = self.shared.lock();
            let relay = state
                .up
                .as_ref()
                .map(|up| up.link.relay)
                .ok_or_else(|| io::Error::other("the frame link is not claimed"))?;
            // To the build environment's MAC address, a broadcast IP
            // address's datagram (the lease's replies) too (GUEST-4).
            let mac = state.peer.unwrap_or(BROADCAST);
            let frame = datagram(mac, (relay, self.port), to, bytes)?;
            state.outbox.push(frame);
            drop(state);
            self.shared.wake.notify_one();
            Ok(())
        })
    }
}

/// An Ethernet frame to `mac` holding a UDP datagram from `from` to `to`.
fn datagram(
    mac: [u8; 6],
    from: (Ipv4Addr, u16),
    to: SocketAddrV4,
    payload: &[u8],
) -> io::Result<Vec<u8>> {
    let caps = ChecksumCapabilities::default();
    let udp_len = 8 + payload.len();
    let ip = Ipv4Repr {
        src_addr: from.0,
        dst_addr: *to.ip(),
        next_header: IpProtocol::Udp,
        payload_len: udp_len,
        hop_limit: 64,
    };
    if ip.buffer_len() + udp_len > MTU {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a datagram larger than the frame link's MTU",
        ));
    }
    let mut packet = vec![0; ip.buffer_len() + udp_len];
    let mut v4 = Ipv4Packet::new_unchecked(&mut packet[..]);
    ip.emit(&mut v4, &caps);
    let mut udp = UdpPacket::new_unchecked(v4.payload_mut());
    UdpRepr {
        src_port: from.1,
        dst_port: to.port(),
    }
    .emit(
        &mut udp,
        &IpAddress::Ipv4(from.0),
        &IpAddress::Ipv4(*to.ip()),
        payload.len(),
        |buf| buf.copy_from_slice(payload),
        &caps,
    );
    Ok(ethernet(mac, IPV4, &packet))
}

#[cfg(test)]
mod tests;
