//! TLS on both sides of the relay, on rustls with graviola's pure-Rust
//! cryptography (design, Decision 5), with no I/O: the connections are
//! driven by whoever owns the streams.
//!
//! - [`Authority`]: the build's certificate authority (GUEST-48), made once
//!   at the claim, its empty CRL (GUEST-24), and a leaf per server name
//!   (GUEST-42), kept for the relay's life. Its key is [`CA_KEY_ALGORITHM`]
//!   and its leaves' are [`LEAF_KEY_ALGORITHM`], both chosen in this module
//!   alone (Decision 6; relay-ecdsa-ca-windows-curl made the authority's
//!   RSA). It is valid from an hour before the claim until [`validity`]'s
//!   end, and every leaf carries its dates, so no leaf outlives it and
//!   nothing rotates (N19).
//! - [`Interceptor`]: the server side on port 443. It refuses a handshake
//!   with no server name (O8) and every handshake past the authority's
//!   not-after (N19), and tells its observer each time; ALPN offers
//!   `http/1.1` alone (Decision 10).
//! - [`upstream`]: the client side, trusting the claim's roots and no others
//!   (CLAIM-26, GUEST-43), offering X25519MLKEM768 first with a key share in
//!   the first `ClientHello`, then X25519 and P-256.
//!
//! TLS 1.2 and 1.3 are offered on both sides.

pub mod der;

use std::collections::HashMap;
use std::fmt;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use graviola::signing::{ecdsa, rsa};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::{ClientConfig, RootCertStore, ServerConfig, version};
use sha1::Sha1;
use sha2::Digest as _;

use crate::clock::Clock;

use der::oid;

/// The algorithm of the authority's key: the one place it is chosen, which
/// [`CA_KEY_SIZE`] and [`ca_signature`] follow. It is RSA and not the leaves'
/// ECDSA because Windows' curl 8.8.0, asked for `--write-out`, fails with
/// error 43 on a chain signed with ECDSA (relay-ecdsa-ca-windows-curl).
pub const CA_KEY_ALGORITHM: &str = "RSA 2048";

/// The size of [`CA_KEY_ALGORITHM`].
const CA_KEY_SIZE: rsa::KeySize = rsa::KeySize::Rsa2048;

/// The `AlgorithmIdentifier` of everything the authority signs: PKCS #1 v1.5
/// and not PSS, which not every old parser knows.
fn ca_signature() -> Vec<u8> {
    der::algorithm_null(oid::SHA256_WITH_RSA)
}

/// The algorithm of the leaves' keys, with which each handshake signs: the
/// one place it is chosen (design, Decision 6). [`LeafCurve`] follows it.
pub const LEAF_KEY_ALGORITHM: &str = "ECDSA P-256";

/// The curve of [`LEAF_KEY_ALGORITHM`].
type LeafCurve = ecdsa::P256;

/// The authority's common name and organization, as the Go relay's.
pub const CA_NAME: &str = "BuildWarden Ephemeral CA";
const CA_ORGANIZATION: &str = "BuildWarden";

/// Where every leaf says the CRL is (GUEST-24).
pub const CRL_URL: &str = "http://artifacts/ca.crl";

/// The one protocol ALPN offers on either side.
pub const ALPN: &[u8] = b"http/1.1";

/// GUEST-42's floor: a leaf is valid at least this long after the claim.
const FLOOR: u64 = 24 * 3600;

/// The margin on each side of the authority's validity.
const MARGIN: u64 = 3600;

/// The authority's not-before and not-after, in Unix seconds, for a claim
/// at `claimed_at` (N19, CLAIM-55): from an hour before the claim to an hour
/// past the longer of 24 hours and `build_timeout_seconds`, capped at the
/// last second X.509 can name.
#[must_use]
pub fn validity(claimed_at: u64, build_timeout_seconds: Option<u64>) -> (u64, u64) {
    let span = build_timeout_seconds.map_or(FLOOR, |t| t.max(FLOOR));
    let not_after = claimed_at
        .saturating_add(span)
        .saturating_add(MARGIN)
        .min(der::LAST_SECOND);
    (claimed_at.saturating_sub(MARGIN), not_after)
}

/// The rustls provider both sides use: graviola's, with the key exchange
/// groups in the relay's order.
#[must_use]
pub fn provider() -> CryptoProvider {
    let mut provider = rustls_graviola::default_provider();
    provider.kx_groups = vec![
        rustls_graviola::kx::X25519MLKEM768,
        &rustls_graviola::kx::X25519,
        &rustls_graviola::kx::P256,
    ];
    provider
}

/// The authority's key, of [`CA_KEY_ALGORITHM`]. graviola's RSA key
/// generation is not side-channel safe; the design's security part
/// (relay-ecdsa-ca-windows-curl) says why that is accepted for a key made
/// once, before the relay serves the build, that lives one build.
struct AuthorityKey {
    secret: rsa::SigningKey,
    spki: Vec<u8>,
    /// The key identifier of RFC 5280's method 1: SHA-1 of the value of the
    /// SPKI's bit string, which for RSA is the DER `RSAPublicKey`.
    id: Vec<u8>,
}

impl AuthorityKey {
    fn generate() -> Result<Self, String> {
        let secret = rsa::SigningKey::generate(CA_KEY_SIZE)
            .map_err(|e| format!("generating the CA's key: {e:?}"))?;
        let public = secret.public_key();
        let mut buf = [0u8; 512];
        let id = Sha1::digest(
            public
                .to_pkcs1_der(&mut buf)
                .map_err(|e| format!("encoding the CA's public key: {e:?}"))?,
        )
        .to_vec();
        let spki = public
            .to_spki_der(&mut buf)
            .map_err(|e| format!("encoding the CA's public key: {e:?}"))?
            .to_vec();
        Ok(Self { secret, spki, id })
    }

    /// `tbs`, which names [`ca_signature`], signed: the whole certificate or
    /// CRL.
    fn sign(&self, tbs: &[u8]) -> Result<Vec<u8>, String> {
        let mut buf = vec![0u8; self.secret.modulus_len_bytes()];
        let signature = self
            .secret
            .sign_pkcs1_sha256(&mut buf, tbs)
            .map_err(|e| format!("signing with the CA's key: {e:?}"))?;
        Ok(der::seq(&[tbs, &ca_signature(), &der::bits(signature)]))
    }
}

/// A leaf's key, of [`LEAF_KEY_ALGORITHM`]: its PKCS #8 and SPKI encodings.
struct LeafKey {
    pkcs8: Vec<u8>,
    spki: Vec<u8>,
}

impl LeafKey {
    fn generate() -> Result<Self, String> {
        let key = ecdsa::SigningKey::<LeafCurve>::generate()
            .map_err(|e| format!("generating a key: {e:?}"))?;
        let mut buf = [0u8; 256];
        let pkcs8 = key
            .to_pkcs8_der(&mut buf)
            .map_err(|e| format!("encoding a key: {e:?}"))?
            .to_vec();
        let spki = key
            .to_spki_der(&mut buf)
            .map_err(|e| format!("encoding a public key: {e:?}"))?
            .to_vec();
        Ok(Self { pkcs8, spki })
    }

    /// The key as rustls signs with it.
    fn rustls(
        self,
        provider: &CryptoProvider,
    ) -> Result<Arc<dyn rustls::sign::SigningKey>, String> {
        let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.pkcs8));
        provider
            .key_provider
            .load_private_key(der)
            .map_err(|e| format!("loading a key: {e}"))
    }
}

/// 128 random bits, as a serial number's magnitude.
fn serial() -> Result<[u8; 16], String> {
    let mut serial = [0u8; 16];
    graviola::random::fill(&mut serial).map_err(|e| format!("reading randomness: {e:?}"))?;
    Ok(serial)
}

/// The build's certificate authority: its certificate, its CRL, and the
/// leaves it has signed.
pub struct Authority {
    key: AuthorityKey,
    name: Vec<u8>,
    der: Vec<u8>,
    pem: String,
    crl: Vec<u8>,
    not_before: u64,
    not_after: u64,
    provider: Arc<CryptoProvider>,
    leaves: Mutex<HashMap<String, Arc<CertifiedKey>>>,
}

impl fmt::Debug for Authority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Authority")
            .field("not_before", &self.not_before)
            .field("not_after", &self.not_after)
            .finish_non_exhaustive()
    }
}

impl Authority {
    /// A new authority for a claim at `claimed_at`, valid as [`validity`]
    /// says, with its CRL: number 1, revoking nothing, its this-update and
    /// next-update the authority's dates (GUEST-24).
    ///
    /// # Errors
    ///
    /// What failed: the random source, or an encoding.
    pub fn new(claimed_at: u64, build_timeout_seconds: Option<u64>) -> Result<Self, String> {
        let (not_before, not_after) = validity(claimed_at, build_timeout_seconds);
        let key = AuthorityKey::generate()?;
        let name = der::name(&[
            (oid::ORGANIZATION, CA_ORGANIZATION),
            (oid::COMMON_NAME, CA_NAME),
        ]);
        let dates = der::seq(&[&der::time(not_before), &der::time(not_after)]);
        let extensions = [
            der::extension(oid::KEY_USAGE, true, &der::tlv(0x03, &[0x01, 0x06])),
            der::extension(
                oid::BASIC_CONSTRAINTS,
                true,
                &der::seq(&[der::TRUE, &der::unsigned(&[0])]),
            ),
            der::extension(oid::SUBJECT_KEY_ID, false, &der::octets(&key.id)),
        ];
        let tbs = der::seq(&[
            &der::explicit(0, &der::unsigned(&[2])),
            &der::unsigned(&serial()?),
            &ca_signature(),
            &name,
            &dates,
            &name,
            &key.spki,
            &der::explicit(3, &der::seq(&extensions.each_ref().map(Vec::as_slice))),
        ]);
        let cert = key.sign(&tbs)?;

        let crl_extensions = [
            der::extension(
                oid::AUTHORITY_KEY_ID,
                false,
                &der::seq(&[&der::tlv(0x80, &key.id)]),
            ),
            der::extension(oid::CRL_NUMBER, false, &der::unsigned(&[1])),
        ];
        let crl_tbs = der::seq(&[
            &der::unsigned(&[1]),
            &ca_signature(),
            &name,
            &der::time(not_before),
            &der::time(not_after),
            &der::explicit(0, &der::seq(&crl_extensions.each_ref().map(Vec::as_slice))),
        ]);
        let crl = key.sign(&crl_tbs)?;

        Ok(Self {
            pem: pem(&cert),
            key,
            name,
            der: cert,
            crl,
            not_before,
            not_after,
            provider: Arc::new(provider()),
            leaves: Mutex::new(HashMap::new()),
        })
    }

    /// The certificate's DER bytes.
    pub fn der(&self) -> &[u8] {
        &self.der
    }

    /// The certificate as PEM: the claim reply's `ca_cert` and `/ca.pem`
    /// (GUEST-23).
    pub fn pem(&self) -> &str {
        &self.pem
    }

    /// The CRL's DER bytes, the same on every request (GUEST-24).
    pub fn crl(&self) -> &[u8] {
        &self.crl
    }

    /// The not-before, in Unix seconds.
    pub fn not_before(&self) -> u64 {
        self.not_before
    }

    /// The not-after, in Unix seconds.
    pub fn not_after(&self) -> u64 {
        self.not_after
    }

    /// The certificate's SHA-256 fingerprint, in lower-case hex, for the log.
    pub fn fingerprint(&self) -> String {
        crate::hex::lower(&sha2::Sha256::digest(&self.der))
    }

    /// The leaf for `server_name`, made the first time it is asked for and
    /// kept for the authority's life: one DNS name, or one IP address when
    /// the name is one, as its subject alternative name; `serverAuth`; the
    /// CRL's URL; the authority's dates. Its chain is the leaf, then the
    /// authority.
    ///
    /// # Errors
    ///
    /// What failed in making it.
    pub fn leaf(&self, server_name: &str) -> Result<Arc<CertifiedKey>, String> {
        let mut leaves = self
            .leaves
            .lock()
            .map_err(|_| "the leaf cache is poisoned".to_owned())?;
        if let Some(leaf) = leaves.get(server_name) {
            return Ok(Arc::clone(leaf));
        }
        let key = LeafKey::generate()?;
        let san = match server_name.parse::<IpAddr>() {
            Ok(IpAddr::V4(ip)) => der::tlv(0x87, &ip.octets()),
            Ok(IpAddr::V6(ip)) => der::tlv(0x87, &ip.octets()),
            Err(_) => der::tlv(0x82, server_name.as_bytes()),
        };
        let crl_point = der::seq(&[&der::seq(&[&der::explicit(
            0,
            &der::explicit(0, &der::tlv(0x86, CRL_URL.as_bytes())),
        )])]);
        let extensions = [
            der::extension(oid::KEY_USAGE, true, &der::tlv(0x03, &[0x07, 0x80])),
            der::extension(
                oid::EXT_KEY_USAGE,
                false,
                &der::seq(&[&der::oid(oid::SERVER_AUTH)]),
            ),
            der::extension(oid::SUBJECT_ALT_NAME, false, &der::seq(&[&san])),
            der::extension(oid::CRL_DISTRIBUTION_POINTS, false, &crl_point),
            der::extension(
                oid::AUTHORITY_KEY_ID,
                false,
                &der::seq(&[&der::tlv(0x80, &self.key.id)]),
            ),
        ];
        let tbs = der::seq(&[
            &der::explicit(0, &der::unsigned(&[2])),
            &der::unsigned(&serial()?),
            &ca_signature(),
            &self.name,
            &der::seq(&[&der::time(self.not_before), &der::time(self.not_after)]),
            &der::name(&[(oid::COMMON_NAME, server_name)]),
            &key.spki,
            &der::explicit(3, &der::seq(&extensions.each_ref().map(Vec::as_slice))),
        ]);
        let cert = self.key.sign(&tbs)?;
        let chain = vec![
            CertificateDer::from(cert),
            CertificateDer::from(self.der.clone()),
        ];
        let leaf = Arc::new(CertifiedKey::new(chain, key.rustls(&self.provider)?));
        leaves.insert(server_name.to_owned(), Arc::clone(&leaf));
        Ok(leaf)
    }
}

/// A certificate as PEM, 64 characters a line.
fn pem(der: &[u8]) -> String {
    let body = crate::base64::encode(der);
    let mut out = String::from("-----BEGIN CERTIFICATE-----\n");
    for line in body.as_bytes().chunks(64) {
        out.push_str(&String::from_utf8_lossy(line));
        out.push('\n');
    }
    out.push_str("-----END CERTIFICATE-----\n");
    out
}

/// Why the interceptor refused a handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The client sent no server name (O8).
    NoServerName,
    /// The authority's not-after has passed (N19).
    PastNotAfter {
        /// The name the client sent.
        server_name: String,
    },
    /// The leaf could not be made.
    Leaf {
        /// The name the client sent.
        server_name: String,
        /// What failed.
        why: String,
    },
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoServerName => f.write_str("a TLS client sent no server name"),
            Self::PastNotAfter { server_name } => {
                write!(
                    f,
                    "a TLS handshake for {server_name} came after the relay's CA expired"
                )
            }
            Self::Leaf { server_name, why } => {
                write!(f, "no certificate for {server_name}: {why}")
            }
        }
    }
}

/// What is told of each refused handshake.
pub type Observer = Box<dyn Fn(&Refused) + Send + Sync>;

/// The server side of port 443: the authority's leaves, under its clock.
pub struct Interceptor {
    authority: Arc<Authority>,
    clock: Arc<dyn Clock>,
    expired: AtomicBool,
    observer: Observer,
}

impl fmt::Debug for Interceptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Interceptor")
            .field("authority", &self.authority)
            .field("expired", &self.expired)
            .finish_non_exhaustive()
    }
}

impl Interceptor {
    /// An interceptor presenting `authority`'s leaves, reading the time from
    /// `clock` and telling `observer` of each refusal.
    pub fn new(authority: Arc<Authority>, clock: Arc<dyn Clock>, observer: Observer) -> Arc<Self> {
        Arc::new(Self {
            authority,
            clock,
            expired: AtomicBool::new(false),
            observer,
        })
    }

    /// The authority.
    pub fn authority(&self) -> &Authority {
        &self.authority
    }

    /// Whether a handshake has been refused because the authority expired:
    /// the completion reports it (N19).
    pub fn expired(&self) -> bool {
        self.expired.load(Ordering::Relaxed)
    }

    /// The rustls server configuration: TLS 1.2 and 1.3, no client
    /// authentication, ALPN `http/1.1` alone, the certificate chosen here.
    ///
    /// # Errors
    ///
    /// What rustls refused.
    pub fn server_config(self: &Arc<Self>) -> Result<Arc<ServerConfig>, String> {
        let mut config = ServerConfig::builder_with_provider(Arc::clone(&self.authority.provider))
            .with_protocol_versions(&[&version::TLS13, &version::TLS12])
            .map_err(|e| format!("the server's TLS configuration: {e}"))?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(Resolver(Arc::clone(self))));
        config.alpn_protocols = vec![ALPN.to_vec()];
        Ok(Arc::new(config))
    }

    fn resolve(&self, server_name: Option<&str>) -> Option<Arc<CertifiedKey>> {
        let Some(server_name) = server_name else {
            (self.observer)(&Refused::NoServerName);
            return None;
        };
        if self.clock.now() > self.authority.not_after {
            if !self.expired.swap(true, Ordering::Relaxed) {
                (self.observer)(&Refused::PastNotAfter {
                    server_name: server_name.to_owned(),
                });
            }
            return None;
        }
        match self.authority.leaf(server_name) {
            Ok(leaf) => Some(leaf),
            Err(why) => {
                (self.observer)(&Refused::Leaf {
                    server_name: server_name.to_owned(),
                    why,
                });
                None
            }
        }
    }
}

/// The certificate resolver rustls calls; a `None` ends the handshake with
/// an alert.
#[derive(Debug)]
struct Resolver(Arc<Interceptor>);

impl ResolvesServerCert for Resolver {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.0.resolve(hello.server_name())
    }
}

/// The client configuration of upstream TLS, trusting `roots` (the claim's
/// DER certificates) and no others: TLS 1.2 and 1.3, X25519MLKEM768 first,
/// ALPN `http/1.1` alone.
///
/// # Errors
///
/// A root rustls cannot use (the claim's read refuses these first), or what
/// rustls refused.
pub fn upstream(roots: &[Vec<u8>]) -> Result<Arc<ClientConfig>, String> {
    let mut store = RootCertStore::empty();
    for (i, root) in roots.iter().enumerate() {
        store
            .add(CertificateDer::from(root.clone()))
            .map_err(|e| format!("upstream root {i}: {e}"))?;
    }
    let mut config = ClientConfig::builder_with_provider(Arc::new(provider()))
        .with_protocol_versions(&[&version::TLS13, &version::TLS12])
        .map_err(|e| format!("the upstream TLS configuration: {e}"))?
        .with_root_certificates(store)
        .with_no_client_auth();
    config.alpn_protocols = vec![ALPN.to_vec()];
    Ok(Arc::new(config))
}

/// Whether rustls accepts `der` as a root: the claim's read refuses one it
/// does not (CLAIM-26).
///
/// # Errors
///
/// rustls's reason.
pub fn check_root(der: &[u8]) -> Result<(), String> {
    RootCertStore::empty()
        .add(CertificateDer::from(der.to_vec()))
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests;
