//! The relay as a native binary, started as `relay-release-forms` FORM-28
//! describes:
//!
//! ```text
//! relay --mode=vm --claim-addr=<address>:<port> --build-if=<name>
//! relay --mode=container --claim-addr=<address>:<port> --build-if=<name>
//! WARDEN_CLAIM_TOKEN=<token>
//! ```
//!
//! It reads its launch values, and refuses them as FORM-29 requires: every
//! problem on its own line of the standard error, then the usage, and exit
//! status 2, before anything is served. In container mode it then serves
//! its claim endpoint, starts relay-core with the claim, and serves the
//! build until SIGTERM or SIGINT. A stop exits 0 after a completion sent
//! with the ledger finished and acknowledged, and 1 otherwise, saying why.
//! vm mode is not served yet: it says so and exits 1.

#![forbid(unsafe_code)]

mod args;
#[cfg(target_os = "linux")]
mod linux;

use std::io::Write as _;
use std::process::ExitCode;

fn main() -> ExitCode {
    let launch = args::parse(
        std::env::args_os().skip(1),
        std::env::var_os(args::TOKEN_VAR),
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
    if launch.mode == args::Mode::Vm {
        let _ = writeln!(
            stderr,
            "relay: vm mode, claim address {}, build interface {}: this build does not serve vm mode yet",
            launch.claim_addr, launch.build_if,
        );
        return ExitCode::FAILURE;
    }
    drop(stderr);
    serve(launch)
}

/// Serves the claim and the build (Linux only).
#[cfg(target_os = "linux")]
fn serve(launch: args::Launch) -> ExitCode {
    linux::serve(launch)
}

/// Elsewhere the binary builds and refuses to run.
#[cfg(not(target_os = "linux"))]
fn serve(_: args::Launch) -> ExitCode {
    let _ = writeln!(std::io::stderr(), "relay: runs on Linux only");
    ExitCode::FAILURE
}
