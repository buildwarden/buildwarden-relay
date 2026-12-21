//! The relay's start and life on Hermit.

use std::io::{self, Write as _};
use std::net::{SocketAddr, SocketAddrV4, UdpSocket};
use std::process::ExitCode;
use std::sync::Arc;

use relay_core::claim::Mode;
use relay_core::claim::endpoint::{Ended, Endpoint};
use relay_core::frames;
use relay_core::log::{Level, Log as _, Stderr};
use relay_core::serve::Server;
use relay_core::start::{Start, random};

use crate::launch::{self, Launch};
use crate::link::{self, Packets};
use crate::net::{self, Reactor};
use crate::platform::Unikernel;

/// The claim's port, as the appliance's.
const CLAIM_PORT: u16 = 8301;

/// Whether an accept failed for the moment, not for good.
fn transient(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::Interrupted
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::OutOfMemory
    )
}

/// Refuses to start, for `why`.
fn refuse(why: &str) -> ExitCode {
    let _ = writeln!(io::stderr(), "relay: {why}");
    ExitCode::FAILURE
}

/// Serves the claim, then the build, for the machine's life.
pub fn main() -> ExitCode {
    // First of all: std's maps take their keys from the same source, and
    // panic without one.
    if let Err(why) = random::<32>() {
        return refuse(&format!(
            "no entropy: the processor has no RDSEED and the machine no virtio entropy device ({why})"
        ));
    }
    let launch = match launch::parse(|name| std::env::var_os(name), std::env::args_os().skip(1)) {
        Ok(launch) => launch,
        Err(problems) => {
            for problem in problems {
                let _ = writeln!(io::stderr(), "{problem}");
            }
            return ExitCode::from(2);
        }
    };
    let packets = match link::open(launch.mac) {
        Ok(socket) => socket,
        Err(why) => return refuse(&why),
    };
    // One thread, on the machine's one processor. No I/O driver: the
    // reactor waits for the sockets.
    match tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    {
        Ok(runtime) => runtime.block_on(run(launch, packets)),
        Err(e) => refuse(&format!("the runtime: {e}")),
    }
}

async fn run(launch: Launch, packets: UdpSocket) -> ExitCode {
    let reactor = Reactor::start(|e| {
        Stderr.event(
            Level::Error,
            &format!("waiting for the sockets died: {e}: the relay stops"),
        );
        std::process::exit(1);
    });
    let reactor = match reactor {
        Ok(reactor) => reactor,
        Err(e) => return refuse(&format!("the reactor: {e}")),
    };
    let packets = match Packets::new(packets, &reactor) {
        Ok(packets) => packets,
        Err(e) => return refuse(&format!("the build link: {e}")),
    };
    let claim_addr = SocketAddr::V4(SocketAddrV4::new(launch.upstream.address, CLAIM_PORT));
    let listener = match net::listen(claim_addr, &reactor) {
        Ok(listener) => listener,
        Err(e) if e.raw_os_error() == Some(hermit_abi::errno::ENETDOWN) => {
            return refuse("no upstream link: no network device but the build link's");
        }
        Err(e) => return refuse(&format!("binding {claim_addr}: {e}")),
    };
    Stderr.event(
        Level::Info,
        &format!(
            "relay {} started: mode vm, claim address {claim_addr}, build link {}",
            env!("CARGO_PKG_VERSION"),
            launch.mac,
        ),
    );
    let server = Server {
        log: Arc::new(Stderr),
        transient,
    };
    // Read from now on, and dropped until the claim.
    let (link, running) = frames::Link::new(Arc::new(packets), Arc::new(Stderr));
    server.keep_serving("the build link's packet socket".to_owned(), running);
    let platform = Unikernel::new(link, launch.upstream, server, &reactor);
    let endpoint = Endpoint::new(Mode::Vm, launch.token, Arc::new(Stderr));
    // The endpoint takes the listener and closes it when it returns, so
    // that no connection is accepted after the 200 (CLAIM-47).
    match endpoint
        .serve(listener, Arc::new(Start::new(Arc::new(platform))))
        .await
    {
        Ok(Ended::Claimed) => {
            // The build is served until the machine is stopped.
            std::future::pending::<()>().await;
            ExitCode::SUCCESS
        }
        // The endpoint has logged the 500 and why.
        Ok(Ended::Spent(_)) => ExitCode::FAILURE,
        Err(e) => {
            Stderr.event(Level::Error, &format!("the claim endpoint: {e}"));
            ExitCode::FAILURE
        }
    }
}
