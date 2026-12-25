use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::ServerCertVerifier as _;
use rustls::pki_types::{CertificateDer, CertificateRevocationListDer, ServerName, UnixTime};
use rustls::{ClientConnection, NamedGroup, RootCertStore, ServerConnection, SignatureScheme};
use sha1::{Digest as _, Sha1};

use super::{
    ALPN, Authority, CA_KEY_ALGORITHM, CA_NAME, Interceptor, LEAF_KEY_ALGORITHM, Refused, der,
    provider, upstream, validity,
};
use crate::clock::{Clock, SystemClock};

struct FixedClock(AtomicU64);

impl Clock for FixedClock {
    fn now(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

fn now() -> u64 {
    SystemClock.now()
}

/// Moves records between the two sides until both finish the handshake, or
/// one fails.
fn handshake(client: &mut ClientConnection, server: &mut ServerConnection) -> Result<(), String> {
    for _ in 0..16 {
        let mut to_server = Vec::new();
        while client.wants_write() {
            client
                .write_tls(&mut to_server)
                .map_err(|e| e.to_string())?;
        }
        if !to_server.is_empty() {
            server
                .read_tls(&mut &to_server[..])
                .map_err(|e| e.to_string())?;
            server
                .process_new_packets()
                .map_err(|e| format!("server: {e}"))?;
        }
        let mut to_client = Vec::new();
        while server.wants_write() {
            server
                .write_tls(&mut to_client)
                .map_err(|e| e.to_string())?;
        }
        if !to_client.is_empty() {
            client
                .read_tls(&mut &to_client[..])
                .map_err(|e| e.to_string())?;
            client
                .process_new_packets()
                .map_err(|e| format!("client: {e}"))?;
        }
        if !client.is_handshaking() && !server.is_handshaking() {
            return Ok(());
        }
    }
    Err("the handshake did not finish".into())
}

type Seen = Arc<Mutex<Vec<Refused>>>;

fn interceptor(clock: Arc<dyn Clock>) -> (Arc<Interceptor>, Seen) {
    let authority = Arc::new(Authority::new(clock.now(), None).unwrap());
    let seen: Seen = Arc::default();
    let log = Arc::clone(&seen);
    let observer = Box::new(move |r: &Refused| log.lock().unwrap().push(r.clone()));
    (Interceptor::new(authority, clock, observer), seen)
}

/// A client trusting `authority` alone, with the relay's provider.
fn client_of(authority: &Authority, name: ServerName<'static>) -> ClientConnection {
    let config = upstream(&[authority.der().to_vec()]).unwrap();
    ClientConnection::new(config, name).unwrap()
}

#[test]
fn validity_covers_the_build_with_a_margin() {
    let t = 1_800_000_000;
    assert_eq!(validity(t, None), (t - 3600, t + 25 * 3600));
    assert_eq!(validity(t, Some(3600)), (t - 3600, t + 25 * 3600));
    assert_eq!(validity(t, Some(48 * 3600)), (t - 3600, t + 49 * 3600));
    assert_eq!(validity(t, Some(u64::MAX)), (t - 3600, der::LAST_SECOND));
    assert_eq!(validity(0, None), (0, 25 * 3600));
}

#[test]
fn times_are_utc_or_generalized_by_year() {
    assert_eq!(der::time(0), b"\x17\x0d700101000000Z");
    // 2049-12-31T23:59:59Z, then the first second of 2050.
    assert_eq!(der::time(2_524_607_999), b"\x17\x0d491231235959Z");
    assert_eq!(der::time(2_524_608_000), b"\x18\x0f20500101000000Z");
    assert_eq!(der::time(u64::MAX), b"\x18\x0f99991231235959Z");
    assert_eq!(der::rfc3339(1_709_210_096), "2024-02-29T12:34:56Z");
}

#[test]
fn der_lengths_and_integers_are_minimal() {
    assert_eq!(der::tlv(0x04, &[7; 3]), [0x04, 3, 7, 7, 7]);
    assert_eq!(der::tlv(0x04, &[0; 200])[..3], [0x04, 0x81, 200]);
    assert_eq!(der::tlv(0x04, &[0; 300])[..4], [0x04, 0x82, 0x01, 0x2c]);
    assert_eq!(der::unsigned(&[0]), [0x02, 1, 0]);
    assert_eq!(der::unsigned(&[0, 0, 0x7f]), [0x02, 1, 0x7f]);
    assert_eq!(der::unsigned(&[0x80]), [0x02, 2, 0, 0x80]);
    assert_eq!(der::directory_string("a b"), [0x13, 3, b'a', b' ', b'b']);
    assert_eq!(der::directory_string("a_b")[0], 0x0c);
}

#[test]
fn a_client_trusting_the_authority_accepts_its_leaf() {
    let (interceptor, seen) = interceptor(Arc::new(SystemClock));
    let mut server = ServerConnection::new(interceptor.server_config().unwrap()).unwrap();
    let name = ServerName::try_from("example.test").unwrap();
    let mut client = client_of(interceptor.authority(), name);
    handshake(&mut client, &mut server).unwrap();

    let chain = client.peer_certificates().unwrap();
    assert_eq!(chain.len(), 2);
    assert_eq!(chain[1].as_ref(), interceptor.authority().der());
    assert_eq!(server.server_name(), Some("example.test"));
    assert_eq!(client.alpn_protocol(), Some(ALPN));
    assert!(seen.lock().unwrap().is_empty());

    // One leaf per name, kept.
    let again = interceptor.authority().leaf("example.test").unwrap();
    assert_eq!(again.cert[0].as_ref(), chain[0].as_ref());
}

#[test]
fn the_authority_is_named_and_dated_as_the_design_says() {
    let t = now();
    let authority = Authority::new(t, Some(72 * 3600)).unwrap();
    assert_eq!(authority.not_before(), t - 3600);
    assert_eq!(authority.not_after(), t + 73 * 3600);
    let der = authority.der();
    let has = |needle: &[u8]| der.windows(needle.len()).any(|w| w == needle);
    assert!(has(CA_NAME.as_bytes()));
    assert!(has(&der::time(t + 73 * 3600)));
    // basicConstraints, critical: CA true, path length 0.
    assert!(has(&[
        0x01, 0x01, 0xff, 0x04, 0x08, 0x30, 0x06, 0x01, 0x01, 0xff, 0x02, 0x01, 0x00
    ]));
    // keyUsage, critical: keyCertSign and cRLSign.
    assert!(has(&[0x01, 0x01, 0xff, 0x04, 0x04, 0x03, 0x02, 0x01, 0x06]));
    assert!(authority.pem().starts_with("-----BEGIN CERTIFICATE-----\n"));
    assert!(authority.pem().lines().all(|l| l.len() <= 64));
    assert_eq!(authority.fingerprint().len(), 64);
}

/// The elements inside the DER element `of`, each whole, and its content.
fn elements(of: &[u8]) -> Vec<(&[u8], &[u8])> {
    /// The header's length and the content's.
    fn lengths(der: &[u8]) -> (usize, usize) {
        match der[1] {
            long if long & 0x80 != 0 => {
                let n = usize::from(long & 0x7f);
                let len = der[2..2 + n]
                    .iter()
                    .fold(0, |len, b| len << 8 | usize::from(*b));
                (2 + n, len)
            }
            short => (2, usize::from(short)),
        }
    }
    let (header, len) = lengths(of);
    assert_eq!(of.len(), header + len);
    let mut rest = &of[header..];
    let mut found = Vec::new();
    while !rest.is_empty() {
        let (header, len) = lengths(rest);
        let (whole, after) = rest.split_at(header + len);
        found.push((whole, &whole[header..]));
        rest = after;
    }
    found
}

/// The subjectPublicKeyInfo of a certificate: its algorithm, and the value
/// of its bit string.
fn spki(cert: &[u8]) -> (&[u8], &[u8]) {
    let tbs = elements(cert)[0].0;
    let spki = elements(elements(tbs)[6].0);
    assert_eq!(spki[1].1[0], 0, "unused bits");
    (spki[0].0, &spki[1].1[1..])
}

/// The algorithms are on the wire, byte for byte, as Go's x509 writes them
/// for the Go relay's RSA authority, which Windows' curl 8.8.0 accepts with
/// `--write-out`; and the names the log gives them are true.
#[test]
fn the_authority_signs_with_rsa_and_leaves_keep_p256() {
    // sha256WithRSAEncryption, NULL.
    let signature = [
        0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b, 0x05, 0x00,
    ];
    let authority = Authority::new(now(), None).unwrap();
    let leaf = authority.leaf("example.test").unwrap();
    // The signed part names the algorithm too: after the version and the
    // serial number in a certificate, after the version in a CRL.
    for (what, der, at) in [
        ("authority", authority.der(), 2),
        ("leaf", leaf.cert[0].as_ref(), 2),
        ("CRL", authority.crl(), 1),
    ] {
        let signed = elements(der);
        assert_eq!(signed[1].0, signature, "{what}");
        assert_eq!(elements(signed[0].0)[at].0, signature, "{what}, signed");
    }

    // rsaEncryption, NULL; then RSAPublicKey's modulus, a positive INTEGER.
    let (algorithm, key) = spki(authority.der());
    assert_eq!(
        algorithm,
        [
            0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05,
            0x00
        ]
    );
    let modulus = elements(key)[0].1;
    assert_eq!((modulus[0], modulus[1] >> 7), (0, 1));
    assert_eq!(CA_KEY_ALGORITHM, format!("RSA {}", (modulus.len() - 1) * 8));

    // id-ecPublicKey with prime256v1, and an uncompressed point.
    let (algorithm, key) = spki(leaf.cert[0].as_ref());
    assert_eq!(
        algorithm,
        [
            0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
            0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07
        ]
    );
    assert_eq!((key.len(), key[0]), (65, 0x04));
    assert_eq!(LEAF_KEY_ALGORITHM, "ECDSA P-256");

    // Whatever a client offers, a handshake signs with the leaf's key.
    let signer = leaf
        .key
        .choose_scheme(&[
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::ECDSA_NISTP256_SHA256,
        ])
        .unwrap();
    assert_eq!(signer.scheme(), SignatureScheme::ECDSA_NISTP256_SHA256);
}

/// A chain is built by key identifier on some systems, so the authority's
/// and those that name it are the same bytes: SHA-1 of its `RSAPublicKey`
/// (RFC 5280, 4.2.1.2, method 1).
#[test]
fn the_authoritys_key_identifier_is_its_public_keys_hash_everywhere() {
    let authority = Authority::new(now(), None).unwrap();
    let id = Sha1::digest(spki(authority.der()).1).to_vec();
    let subject = der::extension(der::oid::SUBJECT_KEY_ID, false, &der::octets(&id));
    let issuer = der::extension(
        der::oid::AUTHORITY_KEY_ID,
        false,
        &der::seq(&[&der::tlv(0x80, &id)]),
    );
    let has = |der: &[u8], needle: &[u8]| der.windows(needle.len()).any(|w| w == needle);
    assert!(has(authority.der(), &subject));
    let leaf = authority.leaf("example.test").unwrap();
    assert!(has(leaf.cert[0].as_ref(), &issuer));
    assert!(has(authority.crl(), &issuer));
}

#[test]
fn a_leaf_carries_the_authoritys_dates_the_crl_and_server_auth() {
    let authority = Authority::new(now(), Some(100 * 3600)).unwrap();
    let leaf = authority.leaf("example.test").unwrap();
    let der = leaf.cert[0].as_ref();
    let has = |needle: &[u8]| der.windows(needle.len()).any(|w| w == needle);
    assert!(has(&der::seq(&[
        &der::time(authority.not_before()),
        &der::time(authority.not_after())
    ])));
    assert!(has(super::CRL_URL.as_bytes()));
    assert!(has(super::oid::SERVER_AUTH));
}

#[test]
fn a_leaf_for_an_address_names_it_as_an_ip_address() {
    let authority = Authority::new(now(), None).unwrap();
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(authority.der().to_vec()))
        .unwrap();
    let verifier =
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::new(provider()))
            .with_crls([CertificateRevocationListDer::from(authority.crl().to_vec())])
            .build()
            .unwrap();
    for name in ["10.0.0.1", "2001:db8::1", "example.test"] {
        let leaf = authority.leaf(name).unwrap();
        let server = ServerName::try_from(name).unwrap();
        verifier
            .verify_server_cert(
                &leaf.cert[0],
                &leaf.cert[1..],
                &server,
                &[],
                UnixTime::now(),
            )
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let other = ServerName::try_from("other.test").unwrap();
        assert!(
            verifier
                .verify_server_cert(&leaf.cert[0], &[], &other, &[], UnixTime::now())
                .is_err()
        );
    }
}

#[test]
fn a_handshake_with_no_server_name_is_refused() {
    let (interceptor, seen) = interceptor(Arc::new(SystemClock));
    let mut server = ServerConnection::new(interceptor.server_config().unwrap()).unwrap();
    // rustls sends no server name for an address.
    let name = ServerName::try_from("10.0.0.1").unwrap();
    let mut client = client_of(interceptor.authority(), name);
    assert!(handshake(&mut client, &mut server).is_err());
    assert_eq!(*seen.lock().unwrap(), [Refused::NoServerName]);
    assert!(!interceptor.expired());
}

#[test]
fn a_handshake_past_the_authoritys_not_after_is_refused_and_told_once() {
    let clock = Arc::new(FixedClock(AtomicU64::new(now())));
    let (interceptor, seen) = interceptor(Arc::clone(&clock) as Arc<dyn Clock>);
    let not_after = interceptor.authority().not_after();

    clock.0.store(not_after, Ordering::Relaxed);
    let name = || ServerName::try_from("example.test").unwrap();
    let mut server = ServerConnection::new(interceptor.server_config().unwrap()).unwrap();
    let mut client = client_of(interceptor.authority(), name());
    // The rustls client checks dates by the system clock, which is inside
    // the validity; only the interceptor's clock has moved.
    handshake(&mut client, &mut server).unwrap();

    clock.0.store(not_after + 1, Ordering::Relaxed);
    for _ in 0..2 {
        let mut server = ServerConnection::new(interceptor.server_config().unwrap()).unwrap();
        let mut client = client_of(interceptor.authority(), name());
        assert!(handshake(&mut client, &mut server).is_err());
    }
    assert!(interceptor.expired());
    assert_eq!(
        *seen.lock().unwrap(),
        [Refused::PastNotAfter {
            server_name: "example.test".into()
        }]
    );
}

#[test]
fn upstream_tls_negotiates_the_hybrid_group() {
    let (origin, _) = interceptor(Arc::new(SystemClock));
    let mut server = ServerConnection::new(origin.server_config().unwrap()).unwrap();
    let mut client = client_of(
        origin.authority(),
        ServerName::try_from("origin.test").unwrap(),
    );
    handshake(&mut client, &mut server).unwrap();
    let group = client.negotiated_key_exchange_group().unwrap();
    assert_eq!(group.name(), NamedGroup::X25519MLKEM768);
}

#[test]
fn upstream_tls_trusts_the_claims_roots_and_no_others() {
    let (origin, _) = interceptor(Arc::new(SystemClock));
    let other = Authority::new(now(), None).unwrap();
    let mut server = ServerConnection::new(origin.server_config().unwrap()).unwrap();
    let config = upstream(&[other.der().to_vec()]).unwrap();
    let name = ServerName::try_from("origin.test").unwrap();
    let mut client = ClientConnection::new(config, name).unwrap();
    let err = handshake(&mut client, &mut server).unwrap_err();
    assert!(err.starts_with("client: "), "{err}");
}

#[test]
fn a_root_rustls_cannot_use_is_refused() {
    assert!(super::check_root(&[0x30, 0x00]).is_err());
    assert!(
        upstream(&[vec![0x30, 0x00]])
            .unwrap_err()
            .starts_with("upstream root 0: ")
    );
    let authority = Authority::new(now(), None).unwrap();
    super::check_root(authority.der()).unwrap();
}
