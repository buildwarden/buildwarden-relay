//! The relay on Linux and macOS: its runtime, its sockets, its signals.
//! vm and container mode are Linux's alone; host mode runs on both.

mod frames;
mod host;
#[cfg(target_os = "linux")]
mod kernel;
mod net;
#[cfg(target_os = "linux")]
mod netlink;
#[cfg(target_os = "linux")]
mod vm;

use std::io::Write as _;
use std::process::ExitCode;
use std::sync::{Arc, OnceLock};

use relay_core::claim::Mode;
use relay_core::claim::endpoint::{Ended, Endpoint, Starter};
use relay_core::log::{Level, Log as _, Stderr};
use relay_core::serve::Server;
use relay_core::session::Completion;
use relay_core::start::{Platform, Services, Start};

use crate::args;

/// The build's completion once the relay is claimed, for a stop to read
/// how it ended.
static COMPLETION: OnceLock<Arc<Completion>> = OnceLock::new();

/// The build-facing ports' servers, on this system's sockets.
fn server() -> Server {
    Server {
        log: Arc::new(Stderr),
        transient: net::transient,
    }
}

/// Keeps `services`' completion for a stop to read.
fn keep_completion(services: &Services) {
    let _ = COMPLETION.set(Arc::clone(&services.completion));
}

/// Serves the claim, then the build, until SIGTERM or SIGINT.
pub fn serve(launch: args::Launch) -> ExitCode {
    // Host mode's frame socket is adopted first, before any thread starts
    // or the relay opens a descriptor (frames::adopt).
    let socket = match launch.link {
        args::BuildLink::Fd(fd) => match frames::open(fd) {
            Ok(socket) => Some(socket),
            Err(why) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "relay: --fd={fd} is not a datagram socket: host mode takes the build link's frame socket ({why})"
                );
                return ExitCode::FAILURE;
            }
        },
        args::BuildLink::Interface(_) => None,
    };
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
            Stderr.event(Level::Error, &format!("the runtime: {e}"));
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(run(launch, socket))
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
            let ended = match COMPLETION.get() {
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
            Stderr.event(Level::Info, "stopped after the build's completion");
            0
        }
        Err(why) => {
            Stderr.event(Level::Error, &format!("stopped: {why}"));
            1
        }
    }
}

async fn run(launch: args::Launch, socket: Option<std::os::unix::net::UnixDatagram>) -> ExitCode {
    let link = match &launch.link {
        args::BuildLink::Interface(name) => format!("build interface {name}"),
        args::BuildLink::Fd(fd) => format!("fd {fd}"),
    };
    Stderr.event(
        Level::Info,
        &format!(
            "relay {} started: mode {}, claim address {}, {link}",
            env!("CARGO_PKG_VERSION"),
            launch.mode.name(),
            launch.claim_addr,
        ),
    );
    let (mode, platform) = match platform_of(&launch, socket) {
        Ok(chosen) => chosen,
        Err(why) => {
            let _ = writeln!(std::io::stderr(), "relay: {why}");
            return ExitCode::FAILURE;
        }
    };
    let starter: Arc<dyn Starter> = Arc::new(Start::new(platform));
    let listener = match net::listen(launch.claim_addr).await {
        Ok(listener) => listener,
        Err(e) => {
            Stderr.event(Level::Error, &format!("binding {}: {e}", launch.claim_addr));
            return ExitCode::FAILURE;
        }
    };
    let endpoint = Endpoint::new(mode, launch.token, Arc::new(Stderr));
    // The endpoint takes the listener and closes it when it returns, so
    // that no connection is accepted after the 200 (CLAIM-47).
    match endpoint.serve(listener, starter).await {
        Ok(Ended::Claimed) => {
            // The build is served until the relay is stopped.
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

/// The claim mode and the platform of `launch`'s mode, or why the relay
/// cannot start in it.
fn platform_of(
    launch: &args::Launch,
    socket: Option<std::os::unix::net::UnixDatagram>,
) -> Result<(Mode, Arc<dyn Platform>), String> {
    match (launch.mode, &launch.link, socket) {
        (args::Mode::Host, args::BuildLink::Fd(fd), Some(socket)) => {
            let socket =
                frames::Socket::new(socket).map_err(|e| format!("the frame socket: {e}"))?;
            let (link, running) = relay_core::frames::Link::new(Arc::new(socket), Arc::new(Stderr));
            // Read from now on, and dropped until the claim; a failure of
            // the descriptor ends the relay (decision 11).
            server().keep_serving(format!("the frame socket fd {fd}"), running);
            Ok((Mode::Host, Arc::new(host::Host::new(link))))
        }
        #[cfg(target_os = "linux")]
        (args::Mode::Container, args::BuildLink::Interface(name), _) => Ok((
            Mode::Container,
            Arc::new(kernel::Container {
                build_if: name.clone(),
            }),
        )),
        #[cfg(target_os = "linux")]
        (args::Mode::Vm, args::BuildLink::Interface(name), _) => {
            Ok((Mode::Vm, Arc::new(vm::Vm::new(name)?)))
        }
        (mode, _, _) => Err(format!(
            "--mode={} is not a mode this binary runs on this system",
            mode.name()
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use relay_core::claim::endpoint::{Ended, Endpoint, Starter};
    use relay_core::claim::{Claim, Mode, Refusal};
    use relay_core::collector::tunnel::Tunnel;
    use relay_core::io::BoxFuture;
    use relay_core::log::{Level, Log};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::{net, stop_status};

    struct Started;

    impl Starter for Started {
        fn start(
            &self,
            _: Claim,
            _: Option<Arc<Tunnel>>,
        ) -> BoxFuture<'_, Result<Vec<u8>, Refusal>> {
            Box::pin(async { Ok(b"{}".to_vec()) })
        }
    }

    struct Quiet;

    impl Log for Quiet {
        fn event(&self, _: Level, _: &str) {}
    }

    #[test]
    fn the_claim_endpoint_refuses_connections_after_its_200() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let listener = net::listen(([127, 0, 0, 1], 0).into()).await.unwrap();
            let at = listener.0.local_addr().unwrap();
            let endpoint = Endpoint::new(Mode::Container, "tok".into(), Arc::new(Quiet));
            let served = tokio::spawn(async move { endpoint.serve(listener, Arc::new(Started)).await });

            let claim = r#"{"collector_url":"http://collector.test","upstream_ca_certs":null,"upstream_dns":["10.0.0.53"]}"#;
            let request = format!(
                "POST /v1/claim HTTP/1.1\r\nHost: relay\r\nAuthorization: Bearer tok\r\nContent-Length: {}\r\n\r\n{claim}",
                claim.len()
            );
            let mut claimant = tokio::net::TcpStream::connect(at).await.unwrap();
            claimant.write_all(request.as_bytes()).await.unwrap();
            let mut reply = Vec::new();
            claimant.read_to_end(&mut reply).await.unwrap();
            assert!(reply.starts_with(b"HTTP/1.1 200 "), "{reply:?}");
            assert_eq!(served.await.unwrap().unwrap(), Ended::Claimed);

            let late = tokio::net::TcpStream::connect(at).await;
            assert_eq!(
                late.map(|_| ()).unwrap_err().kind(),
                std::io::ErrorKind::ConnectionRefused
            );
        });
    }

    #[test]
    fn a_stop_exits_0_only_after_a_delivered_completion() {
        assert_eq!(stop_status(Ok(())), 0);
        assert_eq!(stop_status(Err("the ledger was not finished".into())), 1);
    }
}
