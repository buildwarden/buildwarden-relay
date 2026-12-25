//! The relay: its logic, and [`run`], which the binary `relay` is. The library
//! is there for the binary and for one test of xtask's, which reads the
//! truststores with tools relay code may not run (xtask/tests/truststore.rs):
//! it exports what those two use, and the compiler reports what nothing does.
//!
//! What it holds so far:
//!
//! - [`claim`]: the claim's body, read strictly and checked (`relay-claim`);
//! - [`json`], [`base64`] and [`cbor`]: the strict decoders the claim reads
//!   with;
//! - [`guest`]: the pure parts of the guest API: reserved hosts, artifact
//!   names, context paths, exit codes and capture names;
//! - [`http`]: HTTP/1.1 heads, kept as the bytes received, and framing;
//! - [`ledger`]: the ledger's bytes, hashed and signed (build-ledger v1);
//! - [`log`]: the relay's log, which the platform writes, on the standard
//!   error;
//! - [`dns`] and [`dhcp`]: the build link's DNS messages and address lease,
//!   and their servers over the datagram traits;
//! - [`tls`]: the build's certificate authority, its leaves and CRL, and the
//!   TLS configurations of both sides, with no I/O;
//! - [`truststore`]: the authority's certificate as the JKS and PKCS #12
//!   truststores the build fetches;
//! - [`clock`]: the wall clock, injected; [`hex`], lower-case hex;
//! - [`io`]: the byte streams and dialer the relay works through, which the
//!   Linux entry, `unix`, gives it;
//! - [`collector`]: the collector client, and [`ledger::writer`], the
//!   ledger's one writer and the fail-closed state;
//! - [`proxy`]: the proxy on 80 and 443, each exchange recorded, and the
//!   reserved hosts `artifacts` and `cwd`, behind the completion and
//!   fail-closed gates;
//! - [`control`]: the control plane on 8300, the console's budget among it;
//! - [`session`]: the heartbeat and the completion;
//! - [`serve`]: the servers of the build-facing ports, over any listeners;
//! - [`start`]: the start with a claim, over the platform `unix` gives;
//! - [`upstream`]: the proxy's way upstream, under the egress rule and the
//!   claim's roots;
//! - [`args`]: the launch values;
//! - `unix`: the relay on Linux, its runtime, sockets and signals, and the one
//!   directory that opens a socket (docs/invariants.md, "Sockets in one
//!   directory").

#![forbid(unsafe_code)]
// Elsewhere than on Linux the binary only reads its launch values and refuses
// to run: the rest is compiled there for its tests.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

mod args;
mod base64;
mod cbor;
mod claim;
mod clock;
mod collector;
mod control;
mod dhcp;
mod dns;
mod guest;
mod hex;
mod http;
mod io;
mod json;
mod ledger;
mod log;
mod proxy;
mod serve;
mod session;
mod start;
mod tls;
mod truststore;
#[cfg(target_os = "linux")]
mod unix;
mod upstream;

use std::io::Write as _;
use std::process::ExitCode;

pub use clock::{Clock, SystemClock};
pub use tls::Authority;
pub use truststore::{PASSWORD, jks, pkcs12};

/// The version the relay was built as, which its start line gives: a
/// release's build sets `RELAY_VERSION` to its tag's (CONTRIBUTING.md,
/// "Releasing"). It is read as the relay compiles, never as it runs. A build
/// without it is no release and says so.
const VERSION: &str = match option_env!("RELAY_VERSION") {
    Some(version) => version,
    None => "dev",
};

/// The binary: reads the launch values, then serves the claim and the build.
pub fn run() -> ExitCode {
    let launch = args::parse(
        std::env::args_os().skip(1),
        std::env::var_os(claim::token::VAR),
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
