//! vm mode's platform: the relay owns its build interface. A claim with a
//! `build_link` that no other interface uses (CLAIM-36) replaces the
//! interface's IPv4 addresses with the relay's (CLAIM-37) and serves the
//! build environment's lease on it; a claim without one keeps the address
//! already there (CLAIM-38).

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, OnceLock};

use relay_core::claim::{BuildLink, Claim, Refusal, inside, network};
use relay_core::clock::{Clock, SystemClock};
use relay_core::io::{BoxFuture, DatagramDialer, Dialer};
use relay_core::log::Log;
use relay_core::start::{Platform, Segment, Services};
use tokio::net::UdpSocket;

use super::net::{Tcp, UdpDialer};
use super::netlink::{Address, Netlink, Route};
use super::{kernel, platform};

/// The DHCP server's port.
const DHCP: u16 = 67;

/// vm mode's platform.
pub struct Vm {
    build_if: String,
    index: u32,
    lease: OnceLock<BuildLink>,
}

impl Vm {
    /// The platform on interface `build_if`.
    ///
    /// # Errors
    ///
    /// `--build-if=<name>: no such interface`.
    pub fn new(build_if: &str) -> Result<Self, String> {
        let index = nix::net::if_::if_nametoindex(build_if)
            .map_err(|_| format!("--build-if={build_if}: no such interface"))?;
        Ok(Self {
            build_if: build_if.to_owned(),
            index,
            lease: OnceLock::new(),
        })
    }
}

/// Why `link` is used by an interface other than `index` (CLAIM-36): one
/// holds an address inside it, or has a route whose destination lies
/// inside it or equals it. A route that strictly contains it is no use.
#[must_use]
pub fn in_use(
    link: (Ipv4Addr, u8),
    index: u32,
    addresses: &[Address],
    routes: &[Route],
) -> Option<String> {
    let (net, len) = link;
    let held = addresses
        .iter()
        .find(|a| a.index != index && inside(net, len, a.ip))
        .map(|a| format!("interface {} holds {}/{}", a.index, a.ip, a.len));
    let by_route = || {
        routes
            .iter()
            .find(|r| r.index != index && r.len >= len && inside(net, len, r.destination))
            .map(|r| {
                format!(
                    "interface {} has a route to {}/{}",
                    r.index, r.destination, r.len
                )
            })
    };
    held.or_else(by_route)
        .map(|why| format!("build_link {net}/{len} is in use: {why}"))
}

/// Configures interface `index` for `link`, or reads what it holds.
fn configure(index: u32, build_if: &str, link: Option<BuildLink>) -> Result<Segment, Refusal> {
    let mut netlink = Netlink::open().map_err(Refusal::StartFailed)?;
    let addresses = netlink.addresses().map_err(Refusal::StartFailed)?;
    let ours: Vec<Address> = addresses
        .iter()
        .copied()
        .filter(|a| a.index == index)
        .collect();
    let Some(link) = link else {
        // CLAIM-38: the address already there, with its network; which of
        // several is not guessed.
        let kept = match ours.as_slice() {
            [one] => one,
            [] => {
                return Err(Refusal::Refused(format!(
                    "--build-if={build_if} holds no IPv4 address and the claim has no build_link"
                )));
            }
            _ => {
                return Err(Refusal::Refused(format!(
                    "--build-if={build_if} holds more than one IPv4 address and the claim has no build_link"
                )));
            }
        };
        return Ok(Segment {
            relay: kept.ip,
            link: Some((network(kept.ip, kept.len), kept.len)),
            frames: false,
        });
    };
    let routes = netlink.routes().map_err(Refusal::StartFailed)?;
    if let Some(why) = in_use((link.network, link.len), index, &addresses, &routes) {
        return Err(Refusal::Refused(why));
    }
    for address in ours {
        netlink.remove(address).map_err(Refusal::StartFailed)?;
    }
    netlink
        .add(Address {
            index,
            ip: link.relay,
            len: link.len,
        })
        .map_err(Refusal::StartFailed)?;
    netlink.up(index).map_err(Refusal::StartFailed)?;
    Ok(Segment {
        relay: link.relay,
        link: Some((link.network, link.len)),
        frames: false,
    })
}

/// The lease's socket: port 67 on the build interface only, broadcasting.
async fn lease_socket(build_if: &str) -> Result<UdpSocket, String> {
    let socket = UdpSocket::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, DHCP)))
        .await
        .map_err(|e| format!("binding 0.0.0.0:{DHCP}/udp: {e}"))?;
    nix::sys::socket::setsockopt(
        &socket,
        nix::sys::socket::sockopt::BindToDevice,
        &std::ffi::OsString::from(build_if),
    )
    .map_err(|e| format!("binding port {DHCP} to {build_if}: {e}"))?;
    socket
        .set_broadcast(true)
        .map_err(|e| format!("broadcasting on port {DHCP}: {e}"))?;
    Ok(socket)
}

impl Platform for Vm {
    fn configure<'a>(&'a self, claim: &'a Claim) -> BoxFuture<'a, Result<Segment, Refusal>> {
        let (index, build_if, link) = (self.index, self.build_if.clone(), claim.build_link);
        Box::pin(async move {
            let segment = tokio::task::spawn_blocking(move || configure(index, &build_if, link))
                .await
                .map_err(|e| Refusal::StartFailed(format!("configuring the build link: {e}")))??;
            if let Some(link) = link {
                let _ = self.lease.set(link);
            }
            Ok(segment)
        })
    }

    fn listen(&self, services: Services) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            // The lease is served before the claim is answered (CLAIM-37).
            if let Some(link) = self.lease.get().copied() {
                let socket = lease_socket(&self.build_if).await?;
                let name = format!("the lease's socket on {}, port {DHCP}", self.build_if);
                let socket = kernel::serving_udp(socket, name.clone());
                platform::keep_serving(name, relay_core::dhcp::serve(socket, link));
            }
            kernel::serve(services).await
        })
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

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::in_use;
    use crate::unix::netlink::{Address, Route};

    const LINK: (Ipv4Addr, u8) = (Ipv4Addr::new(10, 100, 0, 0), 24);

    fn address(index: u32, a: [u8; 4], len: u8) -> Address {
        Address {
            index,
            ip: Ipv4Addr::from(a),
            len,
        }
    }

    fn route(index: u32, d: [u8; 4], len: u8) -> Route {
        Route {
            index,
            destination: Ipv4Addr::from(d),
            len,
        }
    }

    #[test]
    fn a_link_another_interface_holds_an_address_in_is_in_use() {
        let addresses = [address(3, [10, 100, 0, 9], 16)];
        let why = in_use(LINK, 2, &addresses, &[]).unwrap();
        assert_eq!(
            why,
            "build_link 10.100.0.0/24 is in use: interface 3 holds 10.100.0.9/16"
        );
        // The build interface's own address is no use.
        assert_eq!(in_use(LINK, 3, &addresses, &[]), None);
    }

    #[test]
    fn a_route_inside_or_equal_is_a_use_and_one_that_contains_it_is_not() {
        for r in [
            route(3, [10, 100, 0, 0], 24),
            route(3, [10, 100, 0, 128], 25),
        ] {
            assert!(in_use(LINK, 2, &[], &[r]).is_some(), "{r:?}");
        }
        for r in [
            route(3, [0, 0, 0, 0], 0),
            route(3, [10, 0, 0, 0], 8),
            route(2, [10, 100, 0, 0], 24),
            route(3, [10, 101, 0, 0], 24),
        ] {
            assert_eq!(in_use(LINK, 2, &[], &[r]), None, "{r:?}");
        }
    }
}
