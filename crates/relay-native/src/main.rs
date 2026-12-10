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
//! status 2, before anything is served. It does not serve its claim
//! endpoint yet: with every value well formed, it says so and exits 1.

#![forbid(unsafe_code)]

mod args;

use std::io::Write as _;
use std::process::ExitCode;

fn main() -> ExitCode {
    let launch = args::parse(
        std::env::args_os().skip(1),
        std::env::var_os(args::TOKEN_VAR),
    );
    let mut stderr = std::io::stderr().lock();
    match launch {
        Err(problems) => {
            for problem in problems {
                let _ = writeln!(stderr, "{problem}");
            }
            let _ = writeln!(stderr, "{}", args::USAGE);
            ExitCode::from(2)
        }
        Ok(launch) => {
            let _ = writeln!(
                stderr,
                "relay: {} mode, claim address {}, build interface {}: this build serves nothing yet",
                launch.mode.name(),
                launch.claim_addr,
                launch.build_if,
            );
            ExitCode::FAILURE
        }
    }
}
