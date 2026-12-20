//! Host mode's platform: the relay's own stack on the frame socket `--fd`
//! names (FORM-28). The segment is the claim's `build_link` (CLAIM-39),
//! which a host-mode claim must carry; the relay serves on the frame link
//! alone (GUEST-57), and upstream through the host's own sockets, refusing
//! the host's own ranges (GUEST-46).

use std::sync::{Arc, OnceLock};

use relay_core::claim::{BuildLink, Claim, Refusal};
use relay_core::clock::{Clock, SystemClock};
use relay_core::frames::Link;
use relay_core::io::{BoxFuture, DatagramDialer, Dialer};
use relay_core::log::Log;
use relay_core::start::{Platform, Segment, Services};

use super::net::{Tcp, UdpDialer};
use super::platform::{self, Ports};

/// Host mode's platform.
pub struct Host {
    link: Link,
    /// The build link, once a claim is taken.
    claimed: OnceLock<BuildLink>,
}

impl Host {
    /// The platform on `link`, whose stack already runs.
    pub fn new(link: Link) -> Self {
        Self {
            link,
            claimed: OnceLock::new(),
        }
    }
}

impl Platform for Host {
    fn configure<'a>(&'a self, claim: &'a Claim) -> BoxFuture<'a, Result<Segment, Refusal>> {
        Box::pin(async move {
            // A host-mode claim without one is refused when it is read.
            let link = claim
                .build_link
                .ok_or_else(|| Refusal::Refused("build_link: host mode needs one".to_owned()))?;
            let _ = self.claimed.set(link);
            Ok(Segment {
                relay: link.relay,
                link: Some((link.network, link.len)),
                frames: true,
            })
        })
    }

    fn listen(&self, services: Services) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let link = *self
                .claimed
                .get()
                .ok_or_else(|| "the frame link has no build link".to_owned())?;
            let ports = self.link.claim(link)?;
            // The lease is served before the claim is answered (CLAIM-37).
            let lease = "the frame link's port 67/udp".to_owned();
            platform::keep_serving(lease, relay_core::dhcp::serve(ports.lease, link));
            let on = |port: &str| format!("the frame link's port {port}");
            platform::serve_on(
                &services,
                Ports {
                    proxy: (on("80 and every other"), ports.proxy),
                    intercept: (on("443"), ports.intercept),
                    control: (on("8300"), ports.control),
                    dns_tcp: (on("53/tcp"), ports.dns_tcp),
                    dns_udp: (on("53/udp"), ports.dns),
                },
            );
            Ok(())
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
