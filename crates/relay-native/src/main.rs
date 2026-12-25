//! The relay as a native binary, started as `relay-release-forms` FORM-28
//! describes:
//!
//! ```text
//! relay --mode=vm --claim-addr=<address>:<port> --build-if=<name>
//! relay --mode=container --claim-addr=<address>:<port> --build-if=<name>
//! WARDEN_CLAIM_TOKEN=<token>
//! ```
//!
//! It runs on Linux only: elsewhere it reads its launch values, and refuses
//! them, in the same way, and then refuses to run.
//!
//! It reads its launch values, and refuses them as FORM-29 requires: every
//! problem on its own line of the standard error, then the usage, and exit
//! status 2, before anything is served. It then serves its claim endpoint,
//! configures the build link as its mode says (vm mode: the interface's
//! addresses over route netlink and the lease on port 67; container mode:
//! the interface's one address), starts relay-core with the claim, and
//! serves the build until SIGTERM or SIGINT. A stop exits 0 after a
//! completion sent with the ledger finished and acknowledged, and 1
//! otherwise, saying why.

#![forbid(unsafe_code)]

mod args;
#[cfg(target_os = "linux")]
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

/// Serves the claim and the build.
#[cfg(target_os = "linux")]
fn serve(launch: args::Launch) -> ExitCode {
    unix::serve(launch)
}

/// Elsewhere the binary builds and refuses to run.
#[cfg(not(target_os = "linux"))]
fn serve(_: args::Launch) -> ExitCode {
    let _ = writeln!(std::io::stderr(), "relay: runs on Linux only");
    ExitCode::FAILURE
}
