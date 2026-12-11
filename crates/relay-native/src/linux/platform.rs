//! The platform relay-core starts on: container mode's (CLAIM-40,
//! CLAIM-54), its build-facing listeners bound on the relay's address only
//! (GUEST-2, FORM-36).

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, OnceLock};

use nix::sys::socket::SockaddrIn;
use relay_core::claim::{Claim, Refusal};
use relay_core::clock::{Clock, SystemClock};
use relay_core::io::{BoxFuture, DatagramDialer, Dialer, Listener as _};
use relay_core::log::Log;
use relay_core::proxy::Conn;
use relay_core::session::Completion;
use relay_core::start::{Platform, Segment, Services};
use tokio::net::UdpSocket;

use super::net::{self, Tcp, Udp, UdpDialer};

/// The ports the build reaches the relay on.
pub const PROXY: u16 = 80;
/// Interception.
pub const INTERCEPT: u16 = 443;
/// DNS, over UDP and TCP.
pub const DNS: u16 = 53;

/// The build's completion once the relay is claimed, for a stop to read
/// how it ended.
pub static COMPLETION: OnceLock<Arc<Completion>> = OnceLock::new();

/// The one IPv4 address `name` holds.
///
/// # Errors
///
/// `400 claim refused: ` when it holds none or more than one.
#[cfg(target_os = "linux")]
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
    match found.as_slice() {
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
            interface_address(&self.build_if).map(|relay| Segment { relay, link: None })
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

/// Binds every build-facing port on the relay's address, then serves
/// each: a port that cannot be bound fails the start.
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

    let proxy = Arc::clone(&services.proxy);
    tokio::spawn(async move {
        while let Ok(stream) = proxy_port.accept().await {
            let proxy = Arc::clone(&proxy);
            tokio::spawn(async move { proxy.serve(&mut Conn::new(stream), None).await });
        }
    });
    let proxy = Arc::clone(&services.proxy);
    let config = Arc::clone(&services.intercept);
    tokio::spawn(async move {
        while let Ok(stream) = intercept_port.accept().await {
            let proxy = Arc::clone(&proxy);
            let config = Arc::clone(&config);
            tokio::spawn(async move { proxy.serve_intercepted(stream, config).await });
        }
    });
    let control = Arc::clone(&services.control);
    tokio::spawn(async move {
        while let Ok(stream) = control_port.accept().await {
            let control = Arc::clone(&control);
            tokio::spawn(async move { control.serve(&mut Conn::new(stream)).await });
        }
    });
    let dns = Arc::clone(&services.dns);
    let relay = services.relay;
    tokio::spawn(async move {
        while let Ok(stream) = dns_tcp.accept().await {
            let dns = Arc::clone(&dns);
            tokio::spawn(async move { dns.serve_tcp(stream, relay).await });
        }
    });
    tokio::spawn(Arc::clone(&services.dns).serve_udp(Arc::new(Udp(dns_udp)), relay));
    Ok(())
}
