//! The build link: Hermit's packet socket, which carries whole Ethernet
//! frames of the one NIC `HERMIT_RAW_MAC` names. The kernel keeps that NIC
//! from its own stack, so only relay-core moves a byte between the two.

use std::io;
use std::net::UdpSocket;
use std::os::hermit::io::{FromRawFd as _, OwnedFd};
use std::sync::Arc;

use mio::Interest;
use relay_core::io::{BoxFuture, Frames};

use crate::launch::Mac;
use crate::net::{Direction, Reactor, Watched};

/// Linux's `AF_PACKET` and `SOCK_RAW`, which Hermit's kernel takes and
/// hermit-abi does not name.
const AF_PACKET: i32 = 5;
const SOCK_RAW: i32 = 3;

/// Room for more than a frame of the link: its MTU of 1500 and the header.
const READ: usize = 2048;

/// Opens the packet socket.
///
/// It is called once, from [`open`], before the reactor or any other thread
/// starts.
#[allow(unsafe_code)]
fn socket() -> io::Result<OwnedFd> {
    // SAFETY: `socket` takes three integers and touches no memory of the
    // caller's, so what is at stake is I/O safety alone: a descriptor it
    // answers with (not negative) is open, new, and known to nothing else,
    // and it is adopted here, at once.
    unsafe {
        match hermit_abi::socket(AF_PACKET, SOCK_RAW | hermit_abi::SOCK_NONBLOCK, 0) {
            fd if fd >= 0 => Ok(OwnedFd::from_raw_fd(fd)),
            errno => Err(io::Error::from_raw_os_error(-errno)),
        }
    }
}

/// The packet socket, before the reactor watches it.
///
/// # Errors
///
/// Why there is none, for the console: no NIC has `mac`.
pub fn open(mac: Mac) -> Result<UdpSocket, String> {
    match socket() {
        // The descriptor's reads and writes are those of any datagram
        // socket's, so std's safe type for one serves; it is never bound,
        // connected or asked for an address.
        Ok(fd) => Ok(UdpSocket::from(fd)),
        Err(e) if e.raw_os_error() == Some(hermit_abi::errno::ENETDOWN) => Err(format!(
            "no build link: no network device has the MAC address {mac}"
        )),
        Err(e) => Err(format!("no build link: {e}")),
    }
}

/// The build link's frames.
pub struct Packets(Watched<mio::net::UdpSocket>);

impl Packets {
    /// The frames of `socket`, waited for through `reactor`.
    ///
    /// # Errors
    ///
    /// Why the reactor cannot watch it.
    pub fn new(socket: UdpSocket, reactor: &Arc<Reactor>) -> io::Result<Self> {
        let socket = mio::net::UdpSocket::from_std(socket);
        Watched::new(socket, Interest::READABLE, reactor).map(Self)
    }
}

impl Frames for Packets {
    fn recv(&self) -> BoxFuture<'_, io::Result<Vec<u8>>> {
        Box::pin(async move {
            let mut frame = vec![0; READ];
            let n = self
                .0
                .io(Direction::Read, |socket| socket.recv(&mut frame))
                .await?;
            frame.truncate(n);
            Ok(frame)
        })
    }

    fn send<'a>(&'a self, frame: &'a [u8]) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            match self.0.now(|socket| socket.send(frame)) {
                // A full queue drops the frame, as a lossy link would, and
                // TCP sends it again.
                Err(e) if e.kind() != io::ErrorKind::WouldBlock => Err(e),
                _ => Ok(()),
            }
        })
    }
}
