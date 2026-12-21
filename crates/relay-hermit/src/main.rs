//! The relay as a Hermit unikernel: a vm-mode relay (CLAIM-36 to CLAIM-38)
//! that is its virtual machine's whole software. docs/running.md, "The
//! unikernel", says how it is started and what it refuses.
//!
//! The build link is a NIC the kernel hands over whole, as frames, on which
//! relay-core runs its own stack ([`link`]); the claim and everything
//! upstream are TCP and UDP on the kernel's stack and the other NIC
//! ([`net`]); [`runtime`] is how the relay waits for either. There is no signal: a claimed relay serves until its machine
//! is stopped.
//!
//! It runs on Hermit alone. Elsewhere it builds, so that what needs no
//! kernel is tested on the host, and refuses to run.

// unsafe_code is denied, not forbidden: the one function that opens the
// packet socket is allowed at its site (docs/invariants.md, "No `unsafe`").
#![deny(unsafe_code)]

#[cfg(any(target_os = "hermit", test))]
mod launch;
#[cfg(target_os = "hermit")]
mod link;
#[cfg(any(target_os = "hermit", test))]
mod net;
#[cfg(any(target_os = "hermit", test))]
mod platform;
#[cfg(any(target_os = "hermit", test))]
mod runtime;
#[cfg(target_os = "hermit")]
mod unikernel;

/// Linked by `cargo xtask unikernel build` with the kernel, which starts it.
#[cfg(target_os = "hermit")]
fn main() -> std::process::ExitCode {
    unikernel::main()
}

/// Elsewhere the binary builds and refuses to run.
#[cfg(not(target_os = "hermit"))]
fn main() -> std::process::ExitCode {
    use std::io::Write as _;
    let _ = writeln!(
        std::io::stderr(),
        "relay: this binary runs as a Hermit unikernel only"
    );
    std::process::ExitCode::FAILURE
}
