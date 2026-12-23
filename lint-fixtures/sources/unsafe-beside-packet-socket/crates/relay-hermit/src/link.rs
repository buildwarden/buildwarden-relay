//! A second `unsafe`, beside the packet socket's opening in its own file:
//! the scan allows the opening alone, so this must be reported.

use std::io;
use std::os::hermit::io::{FromRawFd as _, OwnedFd};

const AF_PACKET: i32 = 5;
const SOCK_RAW: i32 = 3;

#[allow(unsafe_code)]
fn socket() -> io::Result<OwnedFd> {
    unsafe {
        match hermit_abi::socket(AF_PACKET, SOCK_RAW | hermit_abi::SOCK_NONBLOCK, 0) {
            fd if fd >= 0 => Ok(OwnedFd::from_raw_fd(fd)),
            errno => Err(io::Error::from_raw_os_error(-errno)),
        }
    }
}

fn close(fd: i32) {
    unsafe { hermit_abi::close(fd) };
}
