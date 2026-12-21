//! The relay as a native binary, started as `relay-release-forms` FORM-28
//! describes:
//!
//! ```text
//! relay --mode=vm --claim-addr=<address>:<port> --build-if=<name>
//! relay --mode=container --claim-addr=<address>:<port> --build-if=<name>
//! relay --mode=host --claim-addr=<address>:<port> --fd=<n>
//! WARDEN_CLAIM_TOKEN=<token>
//! ```
//!
//! On Linux it runs the three modes; on macOS, host mode alone; elsewhere
//! it refuses to run.
//!
//! It reads its launch values, and refuses them as FORM-29 requires: every
//! problem on its own line of the standard error, then the usage, and exit
//! status 2, before anything is served. It then serves its claim endpoint,
//! configures the build link as its mode says (vm mode: the interface's
//! addresses over route netlink and the lease on port 67; container mode:
//! the interface's one address; host mode: the relay's own stack on the
//! frame socket `--fd` names, which it checks at start), starts relay-core
//! with the claim, and
//! serves the build until SIGTERM or SIGINT. A stop exits 0 after a completion sent
//! with the ledger finished and acknowledged, and 1 otherwise, saying why.

// unsafe_code is denied, not forbidden, here alone: the one `unsafe` call
// the relay makes, the adoption of host mode's frame socket, is allowed at
// its site (docs/invariants.md, "No `unsafe`").
#![deny(unsafe_code)]

mod args;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix;

use std::io::Write as _;
use std::process::ExitCode;

fn main() -> ExitCode {
    let launch = args::parse(
        std::env::args_os().skip(1),
        std::env::var_os(relay_core::claim::token::VAR),
    );
    let mut stderr = std::io::stderr().lock();
    let launch = match launch {
        Err(problems) => {
            for problem in problems {
                let _ = writeln!(stderr, "{problem}");
            }
            let _ = writeln!(stderr, "{}", args::USAGE);
            return ExitCode::from(2);
        }
        Ok(launch) => launch,
    };
    drop(stderr);
    serve(launch)
}

/// Serves the claim and the build (Linux and macOS).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn serve(launch: args::Launch) -> ExitCode {
    unix::serve(launch)
}

/// Elsewhere the binary builds and refuses to run.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn serve(_: args::Launch) -> ExitCode {
    let _ = writeln!(std::io::stderr(), "relay: runs on Linux and macOS only");
    ExitCode::FAILURE
}
