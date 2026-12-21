//! The platform relay-core starts on over the kernel's interfaces:
//! container mode's (CLAIM-40, CLAIM-54), and the build-facing listeners
//! of vm and container mode, bound on the relay's address only (GUEST-2,
//! FORM-36). A listener that dies ends the relay with status 1.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use nix::sys::socket::SockaddrIn;
use relay_core::claim::{Claim, Refusal};
use relay_core::clock::{Clock, SystemClock};
use relay_core::io::{BoxFuture, DatagramDialer, Datagrams, Dialer, Listener};
use relay_core::log::{Log, Stderr};
use relay_core::serve::{Ports, Server};
use relay_core::start::{Platform, Segment, Services};
use tokio::net::UdpSocket;

use super::net::{self, Tcp, Udp, UdpDialer};

/// The ports the build reaches the relay on.
pub const PROXY: u16 = 80;
/// Interception.
pub const INTERCEPT: u16 = 443;
/// DNS, over UDP and TCP.
pub const DNS: u16 = 53;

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
        Arc::new(Stderr)
    }
}

/// A build-facing UDP socket that retries a transient receive error.
pub fn serving_udp(socket: UdpSocket, what: String) -> Arc<Serving> {
    Arc::new(Serving {
        socket: Box::new(Udp(socket)),
        what,
        server: super::server(),
    })
}

/// Binds every build-facing port on the relay's address, then serves
/// each: a port that cannot be bound fails the start, and a listener that
/// dies later ends the relay.
pub async fn serve(services: Services) -> Result<(), String> {
    let at = |port: u16| SocketAddr::from((services.relay, port));
    let bind = |port: u16| async move {
        net::listen(at(port))
            .await
            .map(|l| {
                (
                    format!("the listener on {}", at(port)),
                    Box::new(l) as Box<dyn Listener>,
                )
            })
            .map_err(|e| format!("binding {}: {e}", at(port)))
    };
    let proxy = bind(PROXY).await?;
    let intercept = bind(INTERCEPT).await?;
    let control = bind(relay_core::control::PORT).await?;
    let dns_tcp = bind(DNS).await?;
    let dns_udp = UdpSocket::bind(at(DNS))
        .await
        .map_err(|e| format!("binding {}/udp: {e}", at(DNS)))?;
    let name = format!("the socket on {}/udp", at(DNS));
    let dns_udp = (
        name.clone(),
        serving_udp(dns_udp, name) as Arc<dyn Datagrams>,
    );
    super::keep_completion(&services);
    super::server().serve_on(
        &services,
        Ports {
            proxy,
            intercept,
            control,
            dns_tcp,
            dns_udp,
        },
    );
    Ok(())
}

/// A build-facing UDP socket, port 53 or 67: a receive that fails with a
/// [`net::transient`] error is logged and tried again; any other is its
/// server's end.
pub struct Serving {
    /// The socket.
    pub socket: Box<dyn Datagrams>,
    /// What the log calls it.
    pub what: String,
    /// What retries it.
    pub server: Server,
}

impl Datagrams for Serving {
    fn recv(&self) -> BoxFuture<'_, io::Result<(Vec<u8>, SocketAddr)>> {
        Box::pin(self.server.retrying(&self.what, || self.socket.recv()))
    }

    fn send<'a>(&'a self, bytes: &'a [u8], to: SocketAddr) -> BoxFuture<'a, io::Result<()>> {
        self.socket.send(bytes, to)
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::one_address;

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
}
