//! The relay's logic, shared by every entry point: relay-native on the host
//! and relay-hermit on the unikernel.
//!
//! It builds on the host's stable toolchain and on Hermit's pinned nightly
//! (pins.toml), so it uses nothing newer than that nightly's rust-version and
//! no feature gate (docs/invariants.md).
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
//! - [`io`]: the byte streams and dialer relay-core works through, which the
//!   entry point gives it (it opens no socket itself);
//! - [`collector`]: the collector client, and [`ledger::writer`], the
//!   ledger's one writer and the fail-closed state;
//! - [`proxy`]: the proxy on 80 and 443, each exchange recorded, and the
//!   reserved hosts `artifacts` and `cwd`, behind the completion and
//!   fail-closed gates;
//! - [`control`]: the control plane on 8300, the console's budget among it;
//! - [`session`]: the heartbeat and the completion;
//! - [`serve`]: the servers of the build-facing ports, over any listeners;
//! - [`start`]: the start with a claim, over the entry point's platform;
//! - [`upstream`]: the proxy's way upstream, under the egress rule and the
//!   claim's roots;
//! - [`frames`]: the frame path, the relay's own TCP/IP stack on a frame
//!   link (host mode, and the unikernel's frames).

#![forbid(unsafe_code)]

/// The version the relay was built as, which its start line gives: a
/// release's build sets `RELAY_VERSION` to its tag's (CONTRIBUTING.md,
/// "Releasing"). It is read as the relay compiles, never as it runs. A build
/// without it is no release and says so.
pub const VERSION: &str = match option_env!("RELAY_VERSION") {
    Some(version) => version,
    None => "dev",
};

pub mod base64;
pub mod cbor;
pub mod claim;
pub mod clock;
pub mod collector;
pub mod control;
pub mod dhcp;
pub mod dns;
pub mod frames;
pub mod guest;
pub mod hex;
pub mod http;
pub mod io;
pub mod json;
pub mod ledger;
pub mod log;
pub mod proxy;
pub mod serve;
pub mod session;
pub mod start;
pub mod tls;
pub mod truststore;
pub mod upstream;
