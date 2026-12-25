//! The relay's start with a claim (CLAIM-44, CLAIM-50): the [`Starter`]
//! the claim endpoint calls, over the [`Platform`] the Linux entry, `unix`, gives.
//!
//! In order: the build segment configured by the platform, which refuses
//! with `400` before it changes anything (N11); the collector reached, over
//! the tunnel or at its URL; the ledger's key made and its stream opened
//! (`PUT /v1/ledger`); the environment landed (`PUT /v1/environment`,
//! answered 200) and recorded (COLLOUT-27); the CA made; the services built
//! and the platform's listeners started on them; `ready` sent, its failure
//! changing nothing (COLLIN-31); and the identity reply (CLAIM-33). Any
//! failure after the platform's change is `500 relay start failed: `, and
//! the relay is spent.

use std::net::Ipv4Addr;
use std::sync::Arc;

use crate::claim::endpoint::Starter;
use sha2::{Digest as _, Sha256};

use crate::claim::{Capture, Claim, Collector, Refusal, Trailing};
use crate::clock::Clock;
use crate::collector::tunnel::Tunnel;
use crate::collector::{Client, Http1, Transport};
use crate::control::{Control, MAX_OUTPUT};
use crate::dns::resolver::Resolver;
use crate::hex;
use crate::io::{BoxFuture, DatagramDialer, Dialer};
use crate::ledger::writer::{FailClosed, Writer};
use crate::ledger::{self, Ledger};
use crate::log::{Level, Log};
use crate::proxy::{Activity, Complete, Gates, Guest, MAX_ARTIFACT, Proxy, Upstream};
use crate::session::{Completion, Heartbeat, json_string};
use crate::tls::{self, Authority, Interceptor, der};
use crate::truststore;
use crate::upstream::{Connector, Egress, Resolving};

/// What a started relay serves, for the platform's listeners to run.
pub struct Services {
    /// The relay's address on the build segment.
    pub relay: Ipv4Addr,
    /// Ports 80 and, through [`Proxy::serve_intercepted`], 443.
    pub proxy: Arc<Proxy>,
    /// The configuration of port 443's TLS.
    pub intercept: Arc<rustls::ServerConfig>,
    /// Port 8300.
    pub control: Arc<Control>,
    /// Port 53, over UDP and TCP.
    pub dns: Arc<Resolver>,
    /// The completion, for the platform to see the build's end.
    pub completion: Arc<Completion>,
}

/// What the Linux entry gives the start: the build segment, the sockets,
/// the clock.
pub trait Platform: Send + Sync {
    /// Configures the build segment for `claim` (CLAIM-36 to CLAIM-41,
    /// CLAIM-54): the relay's address, or a refusal, `400` only when
    /// nothing has changed.
    fn configure<'a>(&'a self, claim: &'a Claim) -> BoxFuture<'a, Result<Segment, Refusal>>;
    /// Starts the build-facing listeners on `services` (CLAIM-45).
    ///
    /// # Errors
    ///
    /// Why they cannot start.
    fn listen(&self, services: Services) -> BoxFuture<'_, Result<(), String>>;
    /// Opens streams: upstream, and to a collector at its URL.
    fn dialer(&self) -> Arc<dyn Dialer>;
    /// Opens datagram sockets to the resolvers.
    fn datagrams(&self) -> Arc<dyn DatagramDialer>;
    /// The wall clock.
    fn clock(&self) -> Arc<dyn Clock>;
    /// The relay's log.
    fn log(&self) -> Arc<dyn Log>;
}

/// The build segment as the platform configured it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    /// The relay's address on it.
    pub relay: Ipv4Addr,
    /// The build link's network and prefix length, inside which no
    /// upstream address is dialled (CLAIM-41): the claim's `build_link`
    /// (CLAIM-37), or the network of the address a vm-mode relay keeps
    /// (CLAIM-38). None in container mode, where no upstream address is
    /// refused at all (GUEST-46).
    pub link: Option<(Ipv4Addr, u8)>,
}

/// What the log says of a claim taken: the collector and the capture
/// mode, the resolvers, the upstream roots, the relay's address and build
/// link, the exceptions to what is refused upstream, the wait at the
/// completion, and the CA.
fn claimed(log: &dyn Log, claim: &Claim, segment: Segment, ca: &Authority) {
    let collector = match &claim.collector {
        Collector::Tunnel => "the tunnel".to_owned(),
        Collector::Url(url) => format!("{}:{}", url.host, url.port),
    };
    let capture = match claim.capture {
        Capture::Nothing => "none",
        Capture::Headers => "headers",
        Capture::Bodies => "bodies",
        Capture::All => "all",
    };
    log.event(
        Level::Info,
        &format!("claimed: collector {collector}, capture {capture}"),
    );
    let resolvers: Vec<String> = claim.upstream_dns.iter().map(ToString::to_string).collect();
    log.event(
        Level::Info,
        &format!("resolvers from the claim: {}", resolvers.join(", ")),
    );
    match &claim.upstream_roots {
        None => log.event(Level::Info, "upstream TLS off (upstream_ca_certs null)"),
        Some(roots) => {
            let prints: Vec<String> = roots
                .iter()
                .map(|der| format!("SHA-256 {}", hex::lower(&Sha256::digest(der))))
                .collect();
            log.event(
                Level::Info,
                &format!("upstream roots: {}: {}", roots.len(), prints.join(", ")),
            );
        }
    }
    let link = segment
        .link
        .map_or_else(|| "none".to_owned(), |(net, len)| format!("{net}/{len}"));
    log.event(
        Level::Info,
        &format!("relay address {}, build link {link}", segment.relay),
    );
    let exceptions: Vec<String> = claim
        .upstream_allow
        .iter()
        .map(|(net, len)| match len {
            32 => net.to_string(),
            _ => format!("{net}/{len}"),
        })
        .collect();
    let exceptions = if exceptions.is_empty() {
        "none".to_owned()
    } else {
        exceptions.join(", ")
    };
    log.event(Level::Info, &format!("upstream exceptions: {exceptions}"));
    let wait = match claim.trailing_download_timeout {
        Trailing::None => "none".to_owned(),
        Trailing::Seconds(limit) => format!("up to {limit}s"),
        Trailing::Unlimited => "until every exchange in progress has ended".to_owned(),
    };
    log.event(Level::Info, &format!("wait at completion: {wait}"));
    log.event(
        Level::Info,
        &format!(
            "CA: {}, leaves {}, valid {} to {}, SHA-256 {}",
            tls::CA_KEY_ALGORITHM,
            tls::LEAF_KEY_ALGORITHM,
            der::rfc3339(ca.not_before()),
            der::rfc3339(ca.not_after()),
            ca.fingerprint()
        ),
    );
}

/// Bytes from the machine's random source.
///
/// # Errors
///
/// Why nothing can be read from it.
pub fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0; N];
    graviola::random::fill(&mut bytes).map_err(|e| format!("reading randomness: {e:?}"))?;
    Ok(bytes)
}

/// The identity reply's body (CLAIM-33).
#[must_use]
pub fn identity(ca_pem: &str, ledger_public_key: &str) -> Vec<u8> {
    format!(
        "{{\"ca_cert\":{},\"ledger_public_key\":{}}}",
        json_string(ca_pem),
        json_string(ledger_public_key)
    )
    .into_bytes()
}

/// The [`Starter`] over a platform.
pub struct Start {
    platform: Arc<dyn Platform>,
}

impl Start {
    /// A start over `platform`.
    #[must_use]
    pub fn new(platform: Arc<dyn Platform>) -> Self {
        Self { platform }
    }

    async fn run(&self, claim: Claim, tunnel: Option<Arc<Tunnel>>) -> Result<Vec<u8>, Refusal> {
        let segment = self.platform.configure(&claim).await?;
        self.started(claim, tunnel, segment)
            .await
            .map_err(Refusal::StartFailed)
    }

    /// The collector's client, over the tunnel or at its URL.
    fn client(
        claim: &Claim,
        tunnel: Option<Arc<Tunnel>>,
        dialer: &Arc<dyn Dialer>,
        log: Arc<dyn Log>,
    ) -> Result<Client, String> {
        let transport: Arc<dyn Transport> = match (&claim.collector, tunnel) {
            (Collector::Tunnel, Some(tunnel)) => tunnel,
            (Collector::Tunnel, None) => return Err("the tunnel is not open".into()),
            (Collector::Url(url), _) => Arc::new(Http1::new(
                Arc::clone(dialer),
                url.host.clone(),
                url.port,
                url.base_path.clone(),
            )),
        };
        Ok(Client::new(transport, claim.collector_token.clone(), log))
    }

    /// The ledger: its key, its stream, and the environment before its
    /// record (COLLOUT-27). The writer, its fail-closed state and the public
    /// key in hex.
    async fn ledger(
        claim: &Claim,
        client: &Client,
    ) -> Result<(Writer, Arc<FailClosed>, String), String> {
        let key = random()?;
        let signer = ledger::signer("ed25519-sha512", &key)?;
        let kind = claim.environment.as_ref().map(|e| e.kind.as_str());
        let (ledger, header) = Ledger::start(signer, kind);
        let public_key = crate::hex::lower(&ledger.public_key());
        let upload = client.upload("/v1/ledger", false).await?;
        let failed = Arc::new(FailClosed::default());
        let log = Arc::clone(client.log());
        let writer = Writer::start(ledger, header, upload, Arc::clone(&failed), log);
        if let Some(environment) = claim.environment.clone() {
            client
                .store("PUT", "/v1/environment", "", environment.payload.clone())
                .await?;
            writer.environment(environment).await?;
        }
        Ok((writer, failed, public_key))
    }

    async fn started(
        &self,
        claim: Claim,
        tunnel: Option<Arc<Tunnel>>,
        segment: Segment,
    ) -> Result<Vec<u8>, String> {
        let relay = segment.relay;
        let dialer = self.platform.dialer();
        let log = self.platform.log();
        // The resolvers come first: a collector_url's name is theirs to
        // resolve (CLAIM-31).
        let first_id = random()?;
        let resolver = Resolver::new(
            claim.upstream_dns.clone(),
            self.platform.datagrams(),
            Arc::clone(&dialer),
            u16::from_be_bytes(first_id),
            Arc::clone(&log),
        );
        let to_collector: Arc<dyn Dialer> =
            Arc::new(Resolving::new(Arc::clone(&resolver), Arc::clone(&dialer)));
        let client = Self::client(&claim, tunnel, &to_collector, Arc::clone(&log))?;
        let (writer, failed, public_key) = Self::ledger(&claim, &client).await?;

        // The CA, and the services over it.
        let clock = self.platform.clock();
        let authority = Arc::new(Authority::new(clock.now(), claim.build_timeout_seconds)?);
        let pem = authority.pem().to_owned();
        let ca_pem = pem.as_bytes().to_vec();
        let ca_crl = authority.crl().to_vec();
        // The truststores, made once with the authority (GUEST-58).
        let ca_jks = truststore::jks(authority.der(), authority.not_before() * 1000)?;
        let ca_p12 = truststore::pkcs12(authority.der());
        // A refused handshake is logged (O8, N19).
        let refusals = Arc::clone(&log);
        let interceptor = Interceptor::new(
            authority,
            Arc::clone(&clock),
            Box::new(move |refused| refusals.event(Level::Warn, &refused.to_string())),
        );
        let intercept = interceptor.server_config()?;
        let roots = claim
            .upstream_roots
            .as_deref()
            .map(tls::upstream)
            .transpose()?;
        let gates = Gates::new(Arc::clone(&failed));
        claimed(&*log, &claim, segment, interceptor.authority());
        let upstream: Arc<dyn Upstream> = Arc::new(Connector::new(
            Arc::clone(&resolver),
            Arc::clone(&dialer),
            Egress {
                link: segment.link,
                allow: claim.upstream_allow.clone(),
            },
            roots,
            Arc::clone(&log),
        ));
        let heartbeat = Arc::new(Heartbeat::default());
        let completion = Completion::new(
            client.clone(),
            writer.clone(),
            Arc::clone(&gates),
            interceptor,
            clock,
            Arc::clone(&heartbeat),
            claim.trailing_download_timeout,
        );
        let complete = Arc::clone(&completion) as Arc<dyn Complete>;
        let guest = Guest {
            client: client.clone(),
            ca_pem: ca_pem.clone(),
            ca_crl,
            ca_jks,
            ca_p12,
            complete: Arc::clone(&complete),
            artifact_limit: MAX_ARTIFACT,
        };
        let proxy = Arc::new(Proxy::new(
            writer,
            gates,
            upstream,
            Arc::clone(&heartbeat) as Arc<dyn Activity>,
            guest,
            claim.capture,
        ));
        let control = Arc::new(Control::new(
            client.clone(),
            ca_pem,
            complete,
            failed,
            MAX_OUTPUT,
        ));
        let beats = client.clone();
        tokio::spawn(async move { heartbeat.run(&beats).await });
        self.platform
            .listen(Services {
                relay,
                proxy,
                intercept,
                control,
                dns: resolver,
                completion,
            })
            .await?;

        // A ready that is not delivered does not fail the claim.
        let _ = client.signal("/v1/ready", None).await;
        Ok(identity(&pem, &public_key))
    }
}

impl Starter for Start {
    fn start(
        &self,
        claim: Claim,
        tunnel: Option<Arc<Tunnel>>,
    ) -> BoxFuture<'_, Result<Vec<u8>, Refusal>> {
        Box::pin(self.run(claim, tunnel))
    }
}

#[cfg(test)]
mod tests;
