//! The proxy's way upstream (GUEST-43, GUEST-45, GUEST-46): a name
//! resolved through the claim's resolvers, the egress rule applied to every
//! address it resolves to, each address tried in turn (IPv4 first) with
//! 10 s to connect, and TLS under the claim's roots with 10 s for the
//! handshake (O3).
//!
//! With a build link (vm and host mode) every address inside it is refused,
//! the relay's own included, and every loopback, unspecified, private,
//! link-local and cloud metadata address besides, but one that the claim's
//! `upstream_allow` lists; in container mode nothing is (the driver's to
//! bound). The rule is of the build's connections: the relay's own, to its
//! resolvers and to a `collector_url` ([`Resolving`]), are not held to it. A
//! claim with no upstream roots refuses every upstream TLS connection.
//!
//! Each connection opened is logged: the host, the address and port, and
//! over TLS the version, group and suite of a handshake whose certificate
//! was verified. A connection that fails is the proxy's to log, with the
//! `502` it answers.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use tokio_rustls::TlsConnector;

use crate::dns::resolver::Resolver;
use crate::io::{BoxFuture, BoxStream, Dialer, Through};
use crate::log::{Level, Log};
use crate::proxy::Upstream;

/// How long a connection to one address has (O3).
pub const CONNECT_TIME: Duration = Duration::from_secs(10);

/// How long a TLS handshake has, on either side (O3).
pub const HANDSHAKE_TIME: Duration = Duration::from_secs(10);

/// What the relay refuses to connect to on the build's behalf (GUEST-46).
#[derive(Clone, Debug, Default)]
pub struct Egress {
    /// The build link's network and prefix length, every address inside
    /// which is refused whatever `allow` lists. With none (container mode)
    /// no address is refused.
    pub link: Option<(Ipv4Addr, u8)>,
    /// The claim's exceptions to the ranges (CLAIM-56), each a network and
    /// its prefix length.
    pub allow: Vec<(Ipv4Addr, u8)>,
}

/// Why an address is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// It lies inside the build link.
    Link,
    /// It is in one of the ranges, and no exception lists it.
    Range,
}

impl Egress {
    /// Whether `addr` is refused, and why. An IPv4 address mapped into IPv6
    /// is held to the IPv4 rule.
    #[must_use]
    pub fn refuses(&self, addr: IpAddr) -> Option<Refused> {
        let (network, len) = self.link?;
        let addr = addr.to_canonical();
        if let IpAddr::V4(v4) = addr {
            let holds = |&(network, len): &(Ipv4Addr, u8)| crate::claim::inside(network, len, v4);
            if holds(&(network, len)) {
                return Some(Refused::Link);
            }
            if self.allow.iter().any(holds) {
                return None;
            }
        }
        in_ranges(addr).then_some(Refused::Range)
    }
}

/// The cloud metadata addresses refused besides the ranges (GUEST-46);
/// 169.254.169.254 is link-local too.
const METADATA: [Ipv4Addr; 2] = [
    Ipv4Addr::new(169, 254, 169, 254),
    Ipv4Addr::new(100, 100, 100, 200),
];

/// Whether `addr`, which is no IPv4 address mapped into IPv6, is one a relay
/// with a build link refuses but for an exception (GUEST-46): a loopback,
/// unspecified, private (RFC 1918, RFC 4193), link-local unicast or
/// link-local multicast address, or a cloud metadata address.
fn in_ranges(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_unspecified()
                || v4.is_private()
                || v4.is_link_local()
                || crate::claim::inside(Ipv4Addr::new(224, 0, 0, 0), 24, v4)
                || METADATA.contains(&v4)
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || link_local_multicast(v6)
        }
    }
}

/// A multicast address of link-local scope, `ff02::/16` and its flagged
/// forms (RFC 4291, 2.7).
fn link_local_multicast(v6: Ipv6Addr) -> bool {
    v6.is_multicast() && v6.segments()[0] & 0x000f == 2
}

/// Connects upstream for the proxy.
pub struct Connector {
    resolver: Arc<Resolver>,
    dialer: Arc<dyn Dialer>,
    egress: Egress,
    tls: Option<Arc<ClientConfig>>,
    log: Arc<dyn Log>,
}

impl Connector {
    /// A connector resolving through `resolver`, dialing through `dialer`,
    /// refusing by `egress`, with the claim's TLS configuration, `None` when
    /// it gave no roots, and logging each connection to `log`.
    #[must_use]
    pub fn new(
        resolver: Arc<Resolver>,
        dialer: Arc<dyn Dialer>,
        egress: Egress,
        tls: Option<Arc<ClientConfig>>,
        log: Arc<dyn Log>,
    ) -> Self {
        Self {
            resolver,
            dialer,
            egress,
            tls,
            log,
        }
    }

    async fn open(&self, host: &str, port: u16, tls: bool) -> Result<BoxStream, String> {
        let config = match (tls, &self.tls) {
            (false, _) => None,
            (true, Some(config)) => Some(Arc::clone(config)),
            (true, None) => return Err("the claim gave no upstream roots".into()),
        };
        let addrs = self.resolver.lookup(host).await?;
        for addr in &addrs {
            let why = match self.egress.refuses(*addr) {
                None => continue,
                Some(Refused::Link) => "",
                Some(Refused::Range) => {
                    ": a private or local address that upstream_allow does not list"
                }
            };
            return Err(format!("{host} resolves to {addr}, which is refused{why}"));
        }
        let mut stream = None;
        let mut why = format!("{host} has no address");
        for addr in addrs {
            match tokio::time::timeout(CONNECT_TIME, self.dialer.dial(&addr.to_string(), port))
                .await
            {
                Ok(Ok(s)) => {
                    stream = Some((s, addr));
                    break;
                }
                Ok(Err(e)) => why = format!("{addr}:{port}: {e}"),
                Err(_) => why = format!("{addr}:{port}: no connection within 10 s"),
            }
        }
        let (stream, addr) = stream.ok_or(why)?;
        let at = SocketAddr::new(addr, port);
        let Some(config) = config else {
            self.log.event(
                Level::Info,
                &format!("upstream {host}:{port} at {at}: HTTP"),
            );
            return Ok(stream);
        };
        let bare = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host);
        let name = ServerName::try_from(bare.to_owned())
            .map_err(|e| format!("{host} is not a TLS server name: {e}"))?;
        let handshake = TlsConnector::from(config).connect(name, stream);
        match tokio::time::timeout(HANDSHAKE_TIME, handshake).await {
            Ok(Ok(tls)) => {
                let (_, session) = tls.get_ref();
                let version = session
                    .protocol_version()
                    .map_or_else(|| "?".to_owned(), |v| format!("{v:?}"));
                let group = session
                    .negotiated_key_exchange_group()
                    .map_or_else(|| "?".to_owned(), |g| format!("{:?}", g.name()));
                let suite = session
                    .negotiated_cipher_suite()
                    .map_or_else(|| "?".to_owned(), |s| format!("{:?}", s.suite()));
                self.log.event(
                    Level::Info,
                    &format!(
                        "upstream {host}:{port} at {at}: {version}, group {group}, suite {suite}, certificate verified"
                    ),
                );
                Ok(Box::new(Through::new(tls)))
            }
            Ok(Err(e)) => Err(format!("{host}: TLS: {e}")),
            Err(_) => Err(format!("{host}: no TLS handshake within 10 s")),
        }
    }
}

/// A dialer that reaches a host name at the addresses the claim's
/// resolvers give it (CLAIM-31), in order, and an address literal as it
/// is: how the relay reaches a `collector_url` by name.
pub struct Resolving {
    resolver: Arc<Resolver>,
    dialer: Arc<dyn Dialer>,
}

impl Resolving {
    /// A dialer over `dialer` that resolves through `resolver`.
    #[must_use]
    pub fn new(resolver: Arc<Resolver>, dialer: Arc<dyn Dialer>) -> Self {
        Self { resolver, dialer }
    }

    async fn reach(&self, host: &str, port: u16) -> io::Result<BoxStream> {
        let addrs = self.resolver.lookup(host).await.map_err(io::Error::other)?;
        let mut why = io::Error::other(format!("{host} has no address"));
        for addr in addrs {
            match tokio::time::timeout(CONNECT_TIME, self.dialer.dial(&addr.to_string(), port))
                .await
            {
                Ok(Ok(stream)) => return Ok(stream),
                Ok(Err(e)) => why = io::Error::new(e.kind(), format!("{addr}:{port}: {e}")),
                Err(_) => {
                    why = io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("{addr}:{port}: no connection within 10 s"),
                    );
                }
            }
        }
        Err(why)
    }
}

impl Dialer for Resolving {
    fn dial<'a>(&'a self, host: &'a str, port: u16) -> BoxFuture<'a, io::Result<BoxStream>> {
        Box::pin(self.reach(host, port))
    }
}

impl Upstream for Connector {
    fn connect<'a>(
        &'a self,
        host: &'a str,
        port: u16,
        tls: bool,
    ) -> BoxFuture<'a, Result<BoxStream, String>> {
        Box::pin(self.open(host, port, tls))
    }
}

#[cfg(test)]
mod tests;
