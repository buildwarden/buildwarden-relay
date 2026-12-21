//! The build link: Hermit's packet socket, which carries whole Ethernet
//! frames of the one NIC `HERMIT_RAW_MAC` names. The kernel keeps that NIC
//! from its own stack, so only relay-core moves a byte between the two.

use std::io;
use std::net::UdpSocket;
use std::os::hermit::io::{FromRawFd as _, OwnedFd};
use std::sync::Arc;

use relay_core::io::{BoxFuture, Frames};
use tokio::sync::{Mutex, mpsc};

use crate::launch::Mac;
use crate::runtime::{aside, ring};

/// Linux's `AF_PACKET` and `SOCK_RAW`, which Hermit's kernel takes and
/// hermit-abi does not name.
const AF_PACKET: i32 = 5;
const SOCK_RAW: i32 = 3;

/// Room for more than a frame of the link: its MTU of 1500 and the header.
const READ: usize = 2048;

/// The frames that wait between the socket's threads and the runtime, each
/// way: the bursts of a few connections' windows.
const WAITING: usize = 256;

/// Opens the packet socket.
///
/// It is called once, from [`open`], before any other thread starts.
#[allow(unsafe_code)]
fn socket() -> io::Result<OwnedFd> {
    // SAFETY: `socket` takes three integers and touches no memory of the
    // caller's, so what is at stake is I/O safety alone: a descriptor it
    // answers with (not negative) is open, new, and known to nothing else,
    // and it is adopted here, at once.
    unsafe {
        match hermit_abi::socket(AF_PACKET, SOCK_RAW, 0) {
            fd if fd >= 0 => Ok(OwnedFd::from_raw_fd(fd)),
            errno => Err(io::Error::from_raw_os_error(-errno)),
        }
    }
}

/// The packet socket.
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

/// The build link's frames. The socket's calls block, so each way has a
/// thread of its own, as the kernel's other sockets do (net.rs).
pub struct Packets {
    received: Mutex<mpsc::Receiver<io::Result<Vec<u8>>>>,
    send: mpsc::Sender<Vec<u8>>,
}

impl Packets {
    /// The frames of `socket`.
    ///
    /// # Errors
    ///
    /// Why a thread cannot start.
    pub fn new(socket: UdpSocket) -> io::Result<Self> {
        let socket = Arc::new(socket);
        let (give, received) = mpsc::channel(WAITING);
        let (send, mut waiting) = mpsc::channel::<Vec<u8>>(WAITING);
        let reader = Arc::clone(&socket);
        aside(move || {
            let mut frame = vec![0; READ];
            loop {
                let read = reader
                    .recv(&mut frame)
                    .map(|n| frame.get(..n).unwrap_or_default().to_vec());
                let failed = read.is_err();
                if give.blocking_send(read).is_err() || failed {
                    return;
                }
                ring();
            }
        })?;
        aside(move || {
            // A frame that cannot be sent is lost, as on any link; one the
            // device refuses for good fails the reader too.
            while let Some(frame) = waiting.blocking_recv() {
                let _ = socket.send(&frame);
            }
        })?;
        Ok(Self {
            received: Mutex::new(received),
            send,
        })
    }
}

impl Frames for Packets {
    fn recv(&self) -> BoxFuture<'_, io::Result<Vec<u8>>> {
        Box::pin(async move {
            let frame = self.received.lock().await.recv().await;
            frame.unwrap_or_else(|| Err(io::ErrorKind::NotConnected.into()))
        })
    }

    fn send<'a>(&'a self, frame: &'a [u8]) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            // A full queue drops the frame, as a lossy link would, and TCP
            // sends it again.
            let _ = self.send.try_send(frame.to_vec());
            Ok(())
        })
    }
}
