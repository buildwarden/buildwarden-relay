//! The truststores the relay serves its build (`relay-guest-api` GUEST-58 to
//! GUEST-60): its authority's certificate alone, as a JKS keystore at
//! `/ca.jks` and as a PKCS #12 store at `/ca.p12`. Each is derived from the
//! certificate and nothing else, so the same certificate gives the same
//! bytes, in this relay and in any other; both are made once, with the
//! authority, and are not recorded (GUEST-50).
//!
//! Both are written by hand, field by field as the specification states
//! them, on the DER writer the authority uses and the digests the ledger
//! does. They hold no key: their password, `changeit`, is the JDK's default
//! and public, and guards only their integrity.

use sha1::Sha1;
use sha2::{Digest as _, Sha256};

use crate::tls::der;

/// The one entry's alias in both stores (GUEST-59, GUEST-60).
pub const ALIAS: &str = "warden";

/// The password both stores are kept under (GUEST-58).
pub const PASSWORD: &str = "changeit";

/// The PKCS #12 MAC's iteration count (GUEST-60).
pub const MAC_ITERATIONS: u16 = 10_000;

/// The object identifiers of GUEST-60, as their content bytes.
mod oid {
    /// id-data, 1.2.840.113549.1.7.1.
    pub const DATA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x01];
    /// certBag, 1.2.840.113549.1.12.10.1.3.
    pub const CERT_BAG: &[u8] = &[
        0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x0c, 0x0a, 0x01, 0x03,
    ];
    /// x509Certificate, 1.2.840.113549.1.9.22.1.
    pub const X509_CERTIFICATE: &[u8] =
        &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x16, 0x01];
    /// friendlyName, 1.2.840.113549.1.9.20.
    pub const FRIENDLY_NAME: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x14];
    /// Oracle's trusted key usage, 2.16.840.1.113894.746875.1.1, by which
    /// the JDK reads a certBag as a trusted-certificate entry.
    pub const TRUSTED_KEY_USAGE: &[u8] = &[
        0x60, 0x86, 0x48, 0x01, 0x86, 0xf9, 0x66, 0xad, 0xca, 0x7b, 0x01, 0x01,
    ];
    /// anyExtendedKeyUsage, 2.5.29.37.0.
    pub const ANY_EXTENDED_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25, 0x00];
    /// id-sha256, 2.16.840.1.101.3.4.2.1.
    pub const SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
}

/// `cert_der` as GUEST-59's JKS keystore: version 2, one trusted-certificate
/// entry under [`ALIAS`], of type `X.509`, created at `not_before_ms` (the
/// certificate's `NotBefore` in milliseconds), and the integrity digest
/// under [`PASSWORD`]. Byte for byte the truststore the executor writes
/// (`executor-initialize` INIT-27).
///
/// # Errors
///
/// A certificate of 4 GiB or more, which JKS cannot hold.
pub fn jks(cert_der: &[u8], not_before_ms: u64) -> Result<Vec<u8>, String> {
    let len = u32::try_from(cert_der.len()).map_err(|_| {
        format!(
            "a JKS entry cannot hold a certificate of {} bytes",
            cert_der.len()
        )
    })?;
    let mut out = Vec::with_capacity(cert_der.len() + 64);
    out.extend_from_slice(&0xFEED_FEED_u32.to_be_bytes());
    out.extend_from_slice(&2_u32.to_be_bytes()); // the version
    out.extend_from_slice(&1_u32.to_be_bytes()); // one entry
    out.extend_from_slice(&2_u32.to_be_bytes()); // a trusted certificate
    put_utf(&mut out, ALIAS);
    out.extend_from_slice(&not_before_ms.to_be_bytes());
    put_utf(&mut out, "X.509");
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(cert_der);
    let digest = jks_digest(&out, PASSWORD);
    out.extend_from_slice(&digest);
    Ok(out)
}

/// A string as JKS writes one (Java's modified UTF-8, which is ASCII for the
/// two constant strings here): its length in two bytes, then its bytes.
fn put_utf(out: &mut Vec<u8>, text: &str) {
    // Both strings are constants of a few bytes, so the length fits.
    let len = u16::try_from(text.len()).unwrap_or(u16::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(text.as_bytes());
}

/// The JKS integrity digest of `body`, the store before it, under
/// `password`: SHA-1 of the password in UTF-16BE, the ASCII bytes
/// `Mighty Aphrodite`, and `body`.
#[must_use]
pub fn jks_digest(body: &[u8], password: &str) -> [u8; 20] {
    let mut h = Sha1::new();
    h.update(utf16_be(password));
    h.update(b"Mighty Aphrodite");
    h.update(body);
    h.finalize().into()
}

/// `text` in UTF-16BE, as JKS hashes its password and a `BMPString` holds it.
fn utf16_be(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_be_bytes).collect()
}

/// `cert_der` as GUEST-60's PKCS #12 store: one unencrypted `certBag` with
/// Oracle's trusted key usage and the friendly name [`ALIAS`], and an
/// HMAC-SHA256 MAC under [`PASSWORD`], salted from the certificate, over
/// [`MAC_ITERATIONS`].
#[must_use]
pub fn pkcs12(cert_der: &[u8]) -> Vec<u8> {
    let bag = der::seq(&[
        &der::oid(oid::X509_CERTIFICATE),
        &der::explicit(0, &der::octets(cert_der)),
    ]);
    // The attributes in DER's order for a SET OF: the trusted key usage's
    // encoding is the shorter, so it comes first.
    let trusted = der::seq(&[
        &der::oid(oid::TRUSTED_KEY_USAGE),
        &der::set_of_one(&der::oid(oid::ANY_EXTENDED_KEY_USAGE)),
    ]);
    let name = der::seq(&[
        &der::oid(oid::FRIENDLY_NAME),
        &der::set_of_one(&der::tlv(0x1e, &utf16_be(ALIAS))),
    ]);
    let attributes = der::tlv(0x31, &[trusted, name].concat());
    let safe_bag = der::seq(&[
        &der::oid(oid::CERT_BAG),
        &der::explicit(0, &bag),
        &attributes,
    ]);
    let safe_contents = der::seq(&[&safe_bag]);
    let auth_safe = der::seq(&[&der::seq(&[
        &der::oid(oid::DATA),
        &der::explicit(0, &der::octets(&safe_contents)),
    ])]);
    let salt = mac_salt(cert_der);
    let mac = mac(&auth_safe, PASSWORD, &salt, MAC_ITERATIONS);
    let mac_data = der::seq(&[
        &der::seq(&[&der::algorithm(oid::SHA256), &der::octets(&mac)]),
        &der::octets(&salt),
        &der::unsigned(&MAC_ITERATIONS.to_be_bytes()),
    ]);
    der::seq(&[
        &der::unsigned(&[3]),
        &der::seq(&[
            &der::oid(oid::DATA),
            &der::explicit(0, &der::octets(&auth_safe)),
        ]),
        &mac_data,
    ])
}

/// The MAC's salt for a certificate: the first 20 bytes of the SHA-256 of
/// its DER (GUEST-60).
#[must_use]
pub fn mac_salt(cert_der: &[u8]) -> [u8; 20] {
    let hash = Sha256::digest(cert_der);
    let mut salt = [0; 20];
    salt.copy_from_slice(&hash[..20]);
    salt
}

/// The HMAC-SHA256 of `content` under the key [`mac_key`] derives.
#[must_use]
pub fn mac(content: &[u8], password: &str, salt: &[u8], iterations: u16) -> [u8; 32] {
    hmac_sha256(&mac_key(password, salt, iterations), content)
}

/// SHA-256's block size, `v` in RFC 7292 Appendix B and HMAC's `B`.
const BLOCK: usize = 64;

/// HMAC (RFC 2104) with SHA-256, for a key of at most one block.
fn hmac_sha256(key: &[u8; 32], message: &[u8]) -> [u8; 32] {
    let mut padded = [0; BLOCK];
    padded[..key.len()].copy_from_slice(key);
    let inner_pad: Vec<u8> = padded.iter().map(|b| b ^ 0x36).collect();
    let outer_pad: Vec<u8> = padded.iter().map(|b| b ^ 0x5c).collect();
    let inner = Sha256::new()
        .chain_update(&inner_pad)
        .chain_update(message)
        .finalize();
    Sha256::new()
        .chain_update(&outer_pad)
        .chain_update(inner)
        .finalize()
        .into()
}

/// The MAC key: RFC 7292 Appendix B.2 with SHA-256 (u = 32, v = 64), ID 3
/// (a MAC key), and a key of 32 bytes. With n = u there is one block,
/// `A_1`, so the step that adjusts `I` for a next block never runs, and is
/// not written.
fn mac_key(password: &str, salt: &[u8], iterations: u16) -> [u8; 32] {
    // The password as a `BMPString` with its two-byte terminator.
    let mut password = utf16_be(password);
    password.extend_from_slice(&[0, 0]);
    let mut a: [u8; 32] = Sha256::new()
        .chain_update([3; BLOCK])
        .chain_update(fill(salt))
        .chain_update(fill(&password))
        .finalize()
        .into();
    for _ in 1..iterations {
        a = Sha256::digest(a).into();
    }
    a
}

/// `s` repeated to the next whole number of blocks: `S` and `P` of RFC 7292
/// Appendix B.2, step 2 and 3; empty for an empty `s`.
fn fill(s: &[u8]) -> Vec<u8> {
    let len = s.len().div_ceil(BLOCK) * BLOCK;
    s.iter().copied().cycle().take(len).collect()
}

#[cfg(test)]
mod tests;
