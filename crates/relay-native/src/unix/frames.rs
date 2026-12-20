//! Host mode's frame socket (FORM-28, FORM-35): the descriptor `--fd`
//! names, an `AF_UNIX` `SOCK_DGRAM` socket that carries one Ethernet frame
//! per datagram. The relay adopts it once, at start, with the one `unsafe`
//! call the relay makes ([`adopt`]; docs/invariants.md, "No `unsafe`"), and
//! then reads and writes it through tokio's safe `UnixDatagram`.

use std::io;
use std::os::fd::{FromRawFd as _, OwnedFd, RawFd};
use std::os::unix::net::UnixDatagram as StdDatagram;

use nix::errno::Errno;
use nix::sys::socket::{AddressFamily, SockType, SockaddrLike as _, SockaddrStorage, sockopt};
use relay_core::io::{BoxFuture, Frames};
use tokio::net::UnixDatagram;

/// The largest datagram read: more than any Ethernet frame the link
/// carries (an IP MTU of 1500 and its 14-byte header), so that an
/// oversized one is read whole and dropped by the stack, not cut.
const READ: usize = 65_536;

/// Takes ownership of descriptor `fd`.
///
/// It is called once, from [`open`], before any thread starts and before
/// the relay opens any descriptor of its own, and only after `getsockname`
/// has answered for `fd`: so `fd` is open, it is the one the launcher
/// passed (FORM-35: the build link's frame socket, which the relay alone
/// owns), and no other owner in the process can close it or adopt it.
#[allow(unsafe_code)]
fn adopt(fd: RawFd) -> OwnedFd {
    // SAFETY: I/O safety alone is at stake: `fd` is open (getsockname
    // answered for it), and nothing else in the process owns it, since
    // this runs once, before any other thread or descriptor exists, on the
    // descriptor the launcher handed the relay to own (FORM-35).
    unsafe { OwnedFd::from_raw_fd(fd) }
}

/// The frame socket `fd` names, adopted and checked: an open `AF_UNIX`
/// socket of type `SOCK_DGRAM`. Called at start, after the arguments are
/// read and before anything else (docs/invariants.md, "No `unsafe`").
///
/// # Errors
///
/// Why `fd` is not such a socket, for `relay: --fd=<n> is not a datagram
/// socket: ...`.
pub fn open(fd: RawFd) -> Result<StdDatagram, String> {
    let name = nix::sys::socket::getsockname::<SockaddrStorage>(fd).map_err(|e| match e {
        Errno::EBADF => "it is not open".to_owned(),
        Errno::ENOTSOCK => "it is not a socket".to_owned(),
        e => format!("getsockname: {e}"),
    })?;
    let socket = adopt(fd);
    check(
        name.family(),
        nix::sys::socket::getsockopt(&socket, sockopt::SockType),
    )?;
    Ok(StdDatagram::from(socket))
}

/// Whether the family and type of a socket are a frame socket's.
fn check(family: Option<AddressFamily>, kind: nix::Result<SockType>) -> Result<(), String> {
    match family {
        Some(AddressFamily::Unix) => {}
        Some(other) => return Err(format!("its family is {other:?}, not AF_UNIX")),
        None => return Err("its family is not AF_UNIX".to_owned()),
    }
    match kind {
        Ok(SockType::Datagram) => Ok(()),
        Ok(other) => Err(format!("its type is {other:?}, not SOCK_DGRAM")),
        Err(e) => Err(format!("reading its type: {e}")),
    }
}

/// The frame socket, on the runtime.
pub struct Socket(UnixDatagram);

impl Socket {
    /// `socket` on the runtime that is current.
    ///
    /// # Errors
    ///
    /// Why the runtime cannot take it.
    pub fn new(socket: StdDatagram) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        UnixDatagram::from_std(socket).map(Self)
    }
}

/// Whether a send failed for the moment (decision 11): the socket's buffer
/// is full, and the frame is dropped as a lossy link drops it.
fn for_the_moment(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::WouldBlock || e.raw_os_error() == Some(Errno::ENOBUFS as i32)
}

impl Frames for Socket {
    fn recv(&self) -> BoxFuture<'_, io::Result<Vec<u8>>> {
        Box::pin(async move {
            let mut frame = vec![0; READ];
            let n = self.0.recv(&mut frame).await?;
            frame.truncate(n);
            Ok(frame)
        })
    }

    fn send<'a>(&'a self, frame: &'a [u8]) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            match self.0.try_send(frame) {
                Err(e) if !for_the_moment(&e) => Err(e),
                _ => Ok(()),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use nix::errno::Errno;
    use nix::sys::socket::{AddressFamily, SockType};

    use super::{check, for_the_moment};

    #[test]
    fn only_a_unix_datagram_socket_is_a_frame_socket() {
        assert_eq!(
            check(Some(AddressFamily::Unix), Ok(SockType::Datagram)),
            Ok(())
        );
        assert_eq!(
            check(Some(AddressFamily::Unix), Ok(SockType::Stream)),
            Err("its type is Stream, not SOCK_DGRAM".to_owned())
        );
        assert_eq!(
            check(Some(AddressFamily::Inet), Ok(SockType::Datagram)),
            Err("its family is Inet, not AF_UNIX".to_owned())
        );
        assert_eq!(
            check(Some(AddressFamily::Unix), Err(Errno::EINVAL)),
            Err(format!("reading its type: {}", Errno::EINVAL))
        );
    }

    #[test]
    fn a_full_buffer_drops_the_frame_and_anything_else_fails() {
        assert!(for_the_moment(&io::Error::from(io::ErrorKind::WouldBlock)));
        assert!(for_the_moment(&io::Error::from_raw_os_error(
            Errno::ENOBUFS as i32
        )));
        assert!(!for_the_moment(&io::Error::from_raw_os_error(
            Errno::ECONNREFUSED as i32
        )));
    }
}
