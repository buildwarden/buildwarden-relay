//! The relay on Linux: its runtime, its sockets, its signals.

mod log;
mod net;
mod netlink;
mod platform;
mod vm;

use std::io::Write as _;
use std::process::ExitCode;
use std::sync::Arc;

use relay_core::claim::Mode;
use relay_core::claim::endpoint::{Ended, Endpoint, Starter};
use relay_core::start::{Platform, Start};

use crate::args;
use log::Level;

/// Serves the claim, then the build, until SIGTERM or SIGINT.
pub fn serve(launch: args::Launch) -> ExitCode {
    // Before any other thread, so that every one has them blocked.
    stop_on_signal();
    // No core file: the relay's keys live in its memory.
    let _ = nix::sys::resource::setrlimit(nix::sys::resource::Resource::RLIMIT_CORE, 0, 0);
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            log::event(Level::Error, &format!("the runtime: {e}"));
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(run(launch))
}

/// Ends the process on SIGTERM or SIGINT, as PID 1 in a container too:
/// both are blocked in every thread, and one thread waits for them.
fn stop_on_signal() {
    use nix::sys::signal::{SigSet, Signal};
    let mut set = SigSet::empty();
    set.add(Signal::SIGTERM);
    set.add(Signal::SIGINT);
    if set.thread_block().is_ok() {
        std::thread::spawn(move || {
            let _ = set.wait();
            let ended = match platform::COMPLETION.get() {
                None => Err("the relay was not claimed".to_owned()),
                Some(completion) => completion
                    .ended()
                    .unwrap_or_else(|| Err("the build had not completed".to_owned())),
            };
            std::process::exit(stop_status(ended));
        });
    }
}

/// The exit status of a stop: 0 after a completion sent with the ledger
/// finished and acknowledged, otherwise 1, with the reason told.
fn stop_status(ended: Result<(), String>) -> i32 {
    match ended {
        Ok(()) => {
            log::event(Level::Info, "stopped after the build's completion");
            0
        }
        Err(why) => {
            log::event(Level::Error, &format!("stopped: {why}"));
            1
        }
    }
}

async fn run(launch: args::Launch) -> ExitCode {
    log::event(
        Level::Info,
        &format!(
            "relay {} started: mode {}, claim address {}, build interface {}",
            env!("CARGO_PKG_VERSION"),
            launch.mode.name(),
            launch.claim_addr,
            launch.build_if,
        ),
    );
    let (mode, platform): (Mode, Arc<dyn Platform>) = match launch.mode {
        args::Mode::Container => (
            Mode::Container,
            Arc::new(platform::Container {
                build_if: launch.build_if.clone(),
            }),
        ),
        args::Mode::Vm => match vm::Vm::new(&launch.build_if) {
            Ok(vm) => (Mode::Vm, Arc::new(vm)),
            Err(why) => {
                let _ = writeln!(std::io::stderr(), "relay: {why}");
                return ExitCode::FAILURE;
            }
        },
    };
    let starter: Arc<dyn Starter> = Arc::new(Start::new(platform));
    let listener = match net::listen(launch.claim_addr).await {
        Ok(listener) => listener,
        Err(e) => {
            log::event(Level::Error, &format!("binding {}: {e}", launch.claim_addr));
            return ExitCode::FAILURE;
        }
    };
    let endpoint = Endpoint::new(mode, launch.token, Arc::new(log::Stderr));
    match endpoint.serve(listener.as_ref(), starter).await {
        Ok(Ended::Claimed) => {
            // The build is served until the relay is stopped.
            std::future::pending::<()>().await;
            ExitCode::SUCCESS
        }
        // The endpoint has logged the 500 and why.
        Ok(Ended::Spent(_)) => ExitCode::FAILURE,
        Err(e) => {
            log::event(Level::Error, &format!("the claim endpoint: {e}"));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::stop_status;

    #[test]
    fn a_stop_exits_0_only_after_a_delivered_completion() {
        assert_eq!(stop_status(Ok(())), 0);
        assert_eq!(stop_status(Err("the ledger was not finished".into())), 1);
    }
}
