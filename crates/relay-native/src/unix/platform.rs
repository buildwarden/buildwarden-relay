//! The platform relay-core starts on: container mode's (CLAIM-40,
//! CLAIM-54), its build-facing listeners bound on the relay's address only
//! (GUEST-2, FORM-36). A listener that dies ends the relay with status 1.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, OnceLock};

use nix::sys::socket::SockaddrIn;
use relay_core::claim::{Claim, Refusal};
use relay_core::clock::{Clock, SystemClock};
use relay_core::io::{BoxFuture, BoxStream, DatagramDialer, Dialer, Listener};
use relay_core::log::{Level, Log};
use relay_core::proxy::Conn;
use relay_core::session::Completion;
use relay_core::start::{Platform, Segment, Services};
use tokio::net::UdpSocket;

use super::log::Stderr;
use super::net::{self, Serving, Tcp, Udp, UdpDialer};

/// The ports the build reaches the relay on.
pub const PROXY: u16 = 80;
/// Interception.
pub const INTERCEPT: u16 = 443;
/// DNS, over UDP and TCP.
pub const DNS: u16 = 53;

/// The build's completion once the relay is claimed, for a stop to read
/// how it ended.
pub static COMPLETION: OnceLock<Arc<Completion>> = OnceLock::new();

/// The one IPv4 address the interface `name` holds.
///
/// # Errors
///
/// `400 claim refused: ` when it holds none or more than one
/// ([`one_address`]); `500 relay start failed: ` when the interfaces
/// cannot be read.
pub fn interface_address(name: &str) -> Result<Ipv4Addr, Refusal> {
    let addrs = nix::ifaddrs::getifaddrs()
        .map_err(|e| Refusal::StartFailed(format!("reading the interfaces: {e}")))?;
    let found: Vec<Ipv4Addr> = addrs
        .filter(|a| a.interface_name == name)
        .filter_map(|a| {
            a.address
                .and_then(|s| s.as_sockaddr_in().map(SockaddrIn::ip))
        })
        .collect();
    one_address(name, &found)
}

/// Container mode's address (CLAIM-54): the one IPv4 address of `found`,
/// those the interface `name` holds.
///
/// # Errors
///
/// `400 claim refused: ` when there is none or more than one.
pub fn one_address(name: &str, found: &[Ipv4Addr]) -> Result<Ipv4Addr, Refusal> {
    match found {
        [one] => Ok(*one),
        [] => Err(Refusal::Refused(format!(
            "--build-if={name} holds no IPv4 address"
        ))),
        _ => Err(Refusal::Refused(format!(
            "--build-if={name} holds more than one IPv4 address"
        ))),
    }
}

/// Container mode's platform.
pub struct Container {
    /// `--build-if`.
    pub build_if: String,
}

impl Platform for Container {
    fn configure<'a>(&'a self, _: &'a Claim) -> BoxFuture<'a, Result<Segment, Refusal>> {
        // A build_link is refused when the claim is read (CLAIM-40).
        Box::pin(async move {
            interface_address(&self.build_if).map(|relay| Segment {
                relay,
                link: None,
                frames: false,
            })
        })
    }

    fn listen(&self, services: Services) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(serve(services))
    }

    fn dialer(&self) -> Arc<dyn Dialer> {
        Arc::new(Tcp)
    }

    fn datagrams(&self) -> Arc<dyn DatagramDialer> {
        Arc::new(UdpDialer)
    }

    fn clock(&self) -> Arc<dyn Clock> {
        Arc::new(SystemClock)
    }

    fn log(&self) -> Arc<dyn Log> {
        Arc::new(super::log::Stderr)
    }
}

/// Accepts on `listener`, named `what` in the log, and hands each stream
/// to `serve`, until it fails with an error that is not transient, which it
/// returns; a transient one is logged and tried again after a pause.
pub async fn accept_each(
    what: &str,
    listener: &dyn Listener,
    log: &dyn Log,
    mut serve: impl FnMut(BoxStream),
) -> io::Error {
    loop {
        match net::retrying(what, log, || listener.accept()).await {
            Ok(stream) => serve(stream),
            Err(e) => return e,
        }
    }
}

/// Runs `server`, named `what`, for the relay's life: when it ends, with
/// its socket's error, the relay logs why and exits 1 (a listener that
/// dies), since the build can no longer reach that port.
pub fn keep_serving(what: String, server: impl Future<Output = io::Error> + Send + 'static) {
    tokio::spawn(async move {
        let e = server.await;
        super::log::event(Level::Error, &format!("{what} died: {e}: the relay stops"));
        std::process::exit(1);
    });
}

/// A build-facing UDP socket that retries a transient receive error.
pub fn serving_udp(socket: UdpSocket, what: String) -> Arc<Serving> {
    Arc::new(Serving {
        socket: Box::new(Udp(socket)),
        what,
        log: Arc::new(Stderr),
    })
}

/// Binds every build-facing port on the relay's address, then serves
/// each: a port that cannot be bound fails the start, and a listener that
/// dies later ends the relay.
pub async fn serve(services: Services) -> Result<(), String> {
    let _ = COMPLETION.set(Arc::clone(&services.completion));
    let at = |port: u16| SocketAddr::from((services.relay, port));
    let bind = |port: u16| async move {
        net::listen(at(port))
            .await
            .map_err(|e| format!("binding {}: {e}", at(port)))
    };
    let proxy_port = bind(PROXY).await?;
    let intercept_port = bind(INTERCEPT).await?;
    let control_port = bind(relay_core::control::PORT).await?;
    let dns_tcp = bind(DNS).await?;
    let dns_udp = UdpSocket::bind(at(DNS))
        .await
        .map_err(|e| format!("binding {}/udp: {e}", at(DNS)))?;

    let what = |port: u16| format!("the listener on {}", at(port));
    let proxy = Arc::clone(&services.proxy);
    let name = what(PROXY);
    keep_serving(name.clone(), async move {
        accept_each(&name, &proxy_port, &Stderr, |stream| {
            let proxy = Arc::clone(&proxy);
            tokio::spawn(async move { proxy.serve(&mut Conn::new(stream), None).await });
        })
        .await
    });
    let proxy = Arc::clone(&services.proxy);
    let config = Arc::clone(&services.intercept);
    let name = what(INTERCEPT);
    keep_serving(name.clone(), async move {
        accept_each(&name, &intercept_port, &Stderr, |stream| {
            let proxy = Arc::clone(&proxy);
            let config = Arc::clone(&config);
            tokio::spawn(async move { proxy.serve_intercepted(stream, config).await });
        })
        .await
    });
    let control = Arc::clone(&services.control);
    let name = what(relay_core::control::PORT);
    keep_serving(name.clone(), async move {
        accept_each(&name, &control_port, &Stderr, |stream| {
            let control = Arc::clone(&control);
            tokio::spawn(async move { control.serve(&mut Conn::new(stream)).await });
        })
        .await
    });
    let dns = Arc::clone(&services.dns);
    let relay = services.relay;
    let name = what(DNS);
    keep_serving(name.clone(), async move {
        accept_each(&name, &dns_tcp, &Stderr, |stream| {
            let dns = Arc::clone(&dns);
            tokio::spawn(async move { dns.serve_tcp(stream, relay).await });
        })
        .await
    });
    let name = format!("the socket on {}/udp", at(DNS));
    let socket = serving_udp(dns_udp, name.clone());
    keep_serving(name, Arc::clone(&services.dns).serve_udp(socket, relay));
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::net::Ipv4Addr;
    use std::sync::Mutex;

    use relay_core::io::{BoxFuture, BoxStream, Listener};
    use relay_core::log::{Level, Log};

    use super::{accept_each, one_address};

    #[test]
    fn container_mode_takes_the_one_address_and_refuses_none_or_several() {
        let a = Ipv4Addr::new(10, 0, 0, 2);
        let b = Ipv4Addr::new(10, 0, 0, 3);
        assert_eq!(one_address("eth1", &[a]).unwrap(), a);
        for (found, why) in [
            (&[][..], "holds no IPv4 address"),
            (&[a, b], "holds more than one IPv4 address"),
        ] {
            let refused = one_address("eth1", found).unwrap_err();
            assert_eq!(refused.status(), 400, "{found:?}");
            assert_eq!(
                refused.to_string(),
                format!("claim refused: --build-if=eth1 {why}")
            );
        }
    }

    /// A listener that gives what its script says, from the front, then
    /// fails for good.
    struct Script(Mutex<Vec<io::Result<()>>>);

    impl Listener for Script {
        fn accept(&self) -> BoxFuture<'_, io::Result<BoxStream>> {
            let mut script = self.0.lock().unwrap();
            let next = if script.is_empty() {
                Err(io::Error::from_raw_os_error(
                    nix::errno::Errno::EBADF as i32,
                ))
            } else {
                script.remove(0)
            };
            Box::pin(async move { next.map(|()| Box::new(tokio::io::duplex(16).0) as BoxStream) })
        }
    }

    #[derive(Default)]
    struct Lines(Mutex<Vec<String>>);

    impl Log for Lines {
        fn event(&self, level: Level, message: &str) {
            self.0.lock().unwrap().push(format!("{level:?} {message}"));
        }
    }

    #[test]
    fn a_listener_serves_past_a_transient_error_and_ends_with_any_other() {
        let emfile = || io::Error::from_raw_os_error(nix::errno::Errno::EMFILE as i32);
        let listener = Script(Mutex::new(vec![Ok(()), Err(emfile()), Ok(())]));
        let log = Lines::default();
        let mut served = 0;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let ended = runtime.block_on(accept_each("port 80", &listener, &log, |_| served += 1));
        assert_eq!(served, 2);
        assert_eq!(ended.raw_os_error(), Some(nix::errno::Errno::EBADF as i32));
        assert_eq!(
            *log.0.lock().unwrap(),
            [format!("Warn port 80: {}: trying again", emfile())]
        );
    }
}
