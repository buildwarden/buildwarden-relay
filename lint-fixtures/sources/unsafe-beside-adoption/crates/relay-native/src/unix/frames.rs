//! A second `unsafe`, beside the frame socket's adoption in its own file:
//! the scan allows the adoption alone, so this must be reported.

use std::os::fd::{FromRawFd as _, OwnedFd, RawFd};

#[allow(unsafe_code)]
fn adopt(fd: RawFd) -> OwnedFd {
    unsafe { OwnedFd::from_raw_fd(fd) }
}

fn borrow(fd: RawFd) -> std::os::fd::BorrowedFd<'static> {
    unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) }
}
