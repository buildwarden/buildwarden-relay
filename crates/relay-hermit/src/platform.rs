//! The unikernel's platform: vm mode (CLAIM-36 to CLAIM-38) on a build link
//! that carries frames. The relay runs its own stack on that link, so the
//! build interface holds no address before the claim, and upstream it goes
//! through the kernel's.

use std::sync::{Arc, OnceLock};

use relay_core::claim::{BuildLink, Claim, Refusal, inside, network};
use relay_core::clock::{Clock, SystemClock};
use relay_core::frames::Link;
use relay_core::io::{BoxFuture, DatagramDialer, Dialer};
use relay_core::log::Log;
use relay_core::serve::Server;
use relay_core::start::{Platform, Segment, Services};

use crate::launch::Upstream;
use crate::net::{Reactor, Tcp, UdpDialer};

/// The unikernel's platform.
pub struct Unikernel {
    link: Link,
    upstream: Upstream,
    server: Server,
    tcp: Arc<Tcp>,
    udp: Arc<UdpDialer>,
    /// The build link, once a claim is taken.
    claimed: OnceLock<BuildLink>,
}

impl Unikernel {
    /// The platform on `link`, whose stack already runs, with `upstream` as
    /// the kernel configured it and its sockets watched by `reactor`.
    pub fn new(link: Link, upstream: Upstream, server: Server, reactor: &Arc<Reactor>) -> Self {
        Self {
            link,
            upstream,
            server,
            tcp: Arc::new(Tcp::new(reactor)),
            udp: Arc::new(UdpDialer::new(reactor)),
            claimed: OnceLock::new(),
        }
    }
}

/// The segment of a claim's `link`, or why it is refused: there is none, and
/// the build interface holds no address to keep (CLAIM-38), or the upstream
/// link uses its prefix (CLAIM-36): that prefix holds the upstream address
/// or gateway, or equals or lies inside the upstream network.
fn segment(link: Option<BuildLink>, upstream: Upstream) -> Result<(BuildLink, Segment), Refusal> {
    let link = link.ok_or_else(|| {
        Refusal::Refused(
            "the build link holds no IPv4 address and the claim has no build_link".to_owned(),
        )
    })?;
    let Upstream {
        address,
        len,
        gateway,
    } = upstream;
    if link.contains(address)
        || link.contains(gateway)
        || (link.len >= len && inside(network(address, len), len, link.network))
    {
        return Err(Refusal::Refused(format!(
            "build_link {}/{} is in use: the upstream link holds {address}/{len}",
            link.network, link.len
        )));
    }
    Ok((
        link,
        Segment {
            relay: link.relay,
            link: Some((link.network, link.len)),
            // The upstream network is the VM's, not the host's (GUEST-46).
            frames: false,
        },
    ))
}

impl Platform for Unikernel {
    fn configure<'a>(&'a self, claim: &'a Claim) -> BoxFuture<'a, Result<Segment, Refusal>> {
        Box::pin(async move {
            let (link, segment) = segment(claim.build_link, self.upstream)?;
            let _ = self.claimed.set(link);
            Ok(segment)
        })
    }

    fn listen(&self, services: Services) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let link = *self
                .claimed
                .get()
                .ok_or_else(|| "the frame link has no build link".to_owned())?;
            self.server.serve_frames(&services, &self.link, link)
        })
    }

    fn dialer(&self) -> Arc<dyn Dialer> {
        Arc::clone(&self.tcp) as _
    }

    fn datagrams(&self) -> Arc<dyn DatagramDialer> {
        Arc::clone(&self.udp) as _
    }

    fn clock(&self) -> Arc<dyn Clock> {
        Arc::new(SystemClock)
    }

    fn log(&self) -> Arc<dyn Log> {
        Arc::clone(&self.server.log)
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::net::Ipv4Addr;

    use relay_core::claim::{self, Mode};
    use relay_core::io::Frames;
    use relay_core::log::Stderr;

    use super::*;

    const UPSTREAM: Upstream = Upstream {
        address: Ipv4Addr::new(10, 20, 30, 40),
        len: 24,
        gateway: Ipv4Addr::new(10, 20, 30, 1),
    };

    /// A build link on which nothing arrives.
    struct Quiet;

    impl Frames for Quiet {
        fn recv(&self) -> BoxFuture<'_, io::Result<Vec<u8>>> {
            Box::pin(std::future::pending())
        }

        fn send<'a>(&'a self, _: &'a [u8]) -> BoxFuture<'a, io::Result<()>> {
            Box::pin(async { Ok(()) })
        }
    }

    /// What a claim with `build_link` (its JSON, when it has one) gets.
    fn claim(build_link: Option<&str>, upstream: Upstream) -> Result<Segment, String> {
        let build_link =
            build_link.map_or_else(String::new, |link| format!(r#","build_link":{link}"#));
        let body = format!(
            r#"{{"collector_url":"http://collector.test","upstream_ca_certs":null,"upstream_dns":["192.0.2.53"]{build_link}}}"#
        );
        let claim = claim::read(body.as_bytes(), Mode::Vm, false).unwrap();
        let reactor = Reactor::start(|_| {}).unwrap();
        let (link, _running) = Link::new(Arc::new(Quiet), Arc::new(Stderr));
        let server = Server {
            log: Arc::new(Stderr),
            transient: |_| false,
        };
        let platform = Unikernel::new(link, upstream, server, &reactor);
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(platform.configure(&claim))
            .map_err(|refusal| {
                assert_eq!(refusal.status(), 400);
                refusal.to_string()
            })
    }

    /// The link of `a.b.c.0/len`, its first two addresses the relay's and
    /// the build environment's.
    fn link(prefix: &str, len: u8) -> String {
        format!(r#"{{"prefix":"{prefix}.0/{len}","relay":"{prefix}.1","guest":"{prefix}.2"}}"#)
    }

    #[test]
    fn a_claim_without_a_build_link_is_refused() {
        assert_eq!(
            claim(None, UPSTREAM).unwrap_err(),
            "claim refused: the build link holds no IPv4 address and the claim has no build_link"
        );
    }

    #[test]
    fn a_prefix_the_upstream_link_uses_is_refused() {
        let wide = Upstream {
            len: 16,
            ..UPSTREAM
        };
        for (prefix, len, upstream) in [
            // Equal to the upstream network.
            ("10.20.30", 24, UPSTREAM),
            // Holding the upstream address, in a network it contains.
            ("10.20.30", 24, wide),
            // Inside the upstream network, and away from its addresses.
            ("10.20.99", 24, wide),
        ] {
            assert_eq!(
                claim(Some(&link(prefix, len)), upstream).unwrap_err(),
                format!(
                    "claim refused: build_link {prefix}.0/{len} is in use: the upstream link holds 10.20.30.40/{}",
                    upstream.len
                )
            );
        }
        // A gateway outside the upstream network is held to it too.
        let routed = Upstream {
            gateway: Ipv4Addr::new(172, 16, 5, 9),
            ..UPSTREAM
        };
        assert!(claim(Some(&link("172.16.5", 24)), routed).is_err());
    }

    #[test]
    fn any_other_prefix_is_the_segment_with_private_addresses_allowed_upstream() {
        assert_eq!(
            claim(Some(&link("10.20.31", 24)), UPSTREAM).unwrap(),
            Segment {
                relay: Ipv4Addr::new(10, 20, 31, 1),
                link: Some((Ipv4Addr::new(10, 20, 31, 0), 24)),
                frames: false,
            }
        );
    }
}
