//! A DER writer (X.690) for the few structures the relay signs: its
//! authority's certificate, its leaves and its CRL (RFC 5280). It writes
//! only; nothing the relay receives is parsed here.

/// The content bytes of the object identifiers the relay writes.
pub mod oid {
    /// sha256WithRSAEncryption, 1.2.840.113549.1.1.11.
    pub const SHA256_WITH_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b];
    /// id-at-commonName, 2.5.4.3.
    pub const COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];
    /// id-at-organizationName, 2.5.4.10.
    pub const ORGANIZATION: &[u8] = &[0x55, 0x04, 0x0a];
    /// id-ce-subjectKeyIdentifier, 2.5.29.14.
    pub const SUBJECT_KEY_ID: &[u8] = &[0x55, 0x1d, 0x0e];
    /// id-ce-keyUsage, 2.5.29.15.
    pub const KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x0f];
    /// id-ce-subjectAltName, 2.5.29.17.
    pub const SUBJECT_ALT_NAME: &[u8] = &[0x55, 0x1d, 0x11];
    /// id-ce-basicConstraints, 2.5.29.19.
    pub const BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];
    /// id-ce-cRLNumber, 2.5.29.20.
    pub const CRL_NUMBER: &[u8] = &[0x55, 0x1d, 0x14];
    /// id-ce-cRLDistributionPoints, 2.5.29.31.
    pub const CRL_DISTRIBUTION_POINTS: &[u8] = &[0x55, 0x1d, 0x1f];
    /// id-ce-authorityKeyIdentifier, 2.5.29.35.
    pub const AUTHORITY_KEY_ID: &[u8] = &[0x55, 0x1d, 0x23];
    /// id-ce-extKeyUsage, 2.5.29.37.
    pub const EXT_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25];
    /// id-kp-serverAuth, 1.3.6.1.5.5.7.3.1.
    pub const SERVER_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];
}

/// One element: its tag, its length in the shortest form, its content.
#[must_use]
pub fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let len = content.len();
    if len < 0x80 {
        out.push(len.to_be_bytes()[std::mem::size_of::<usize>() - 1]);
    } else {
        let bytes = len.to_be_bytes();
        let skip = bytes.iter().take_while(|b| **b == 0).count();
        let n = bytes.len() - skip;
        out.push(0x80 | n.to_be_bytes()[std::mem::size_of::<usize>() - 1]);
        out.extend_from_slice(&bytes[skip..]);
    }
    out.extend_from_slice(content);
    out
}

/// A SEQUENCE of the elements given, each already encoded.
#[must_use]
pub fn seq(parts: &[&[u8]]) -> Vec<u8> {
    tlv(0x30, &parts.concat())
}

/// A SET of one element.
#[must_use]
pub fn set_of_one(part: &[u8]) -> Vec<u8> {
    tlv(0x31, part)
}

/// An OBJECT IDENTIFIER from its content bytes ([`oid`]).
#[must_use]
pub fn oid(content: &[u8]) -> Vec<u8> {
    tlv(0x06, content)
}

/// A non-negative INTEGER from its big-endian magnitude.
#[must_use]
pub fn unsigned(magnitude: &[u8]) -> Vec<u8> {
    let skip = magnitude.iter().take_while(|b| **b == 0).count();
    let digits = &magnitude[skip..];
    let mut content = Vec::with_capacity(digits.len() + 1);
    if digits.first().is_none_or(|b| b & 0x80 != 0) {
        content.push(0);
    }
    content.extend_from_slice(digits);
    tlv(0x02, &content)
}

/// A BIT STRING of whole bytes.
#[must_use]
pub fn bits(bytes: &[u8]) -> Vec<u8> {
    let mut content = vec![0];
    content.extend_from_slice(bytes);
    tlv(0x03, &content)
}

/// An OCTET STRING.
#[must_use]
pub fn octets(bytes: &[u8]) -> Vec<u8> {
    tlv(0x04, bytes)
}

/// BOOLEAN TRUE.
pub const TRUE: &[u8] = &[0x01, 0x01, 0xff];

/// A directory string: `PrintableString` when every character is one, else
/// `UTF8String`, as Go's x509 writes names.
#[must_use]
pub fn directory_string(text: &str) -> Vec<u8> {
    let printable = text
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b" '()+,-./:=?".contains(&b));
    tlv(if printable { 0x13 } else { 0x0c }, text.as_bytes())
}

/// A Name of one attribute per RDN, in the order given.
#[must_use]
pub fn name(attributes: &[(&[u8], &str)]) -> Vec<u8> {
    let rdns: Vec<Vec<u8>> = attributes
        .iter()
        .map(|(id, value)| set_of_one(&seq(&[&oid(id), &directory_string(value)])))
        .collect();
    let parts: Vec<&[u8]> = rdns.iter().map(Vec::as_slice).collect();
    seq(&parts)
}

/// An `AlgorithmIdentifier` with no parameters, as SHA-256's is written.
#[must_use]
pub fn algorithm(id: &[u8]) -> Vec<u8> {
    seq(&[&oid(id)])
}

/// An `AlgorithmIdentifier` with explicit NULL parameters, as the RSA
/// signatures' must have (RFC 4055, 5).
#[must_use]
pub fn algorithm_null(id: &[u8]) -> Vec<u8> {
    seq(&[&oid(id), &[0x05, 0x00]])
}

/// An Extension: its identifier, whether it is critical, and its value's
/// encoding, wrapped in the OCTET STRING the extension carries.
#[must_use]
pub fn extension(id: &[u8], critical: bool, value: &[u8]) -> Vec<u8> {
    if critical {
        seq(&[&oid(id), TRUE, &octets(value)])
    } else {
        seq(&[&oid(id), &octets(value)])
    }
}

/// An explicitly tagged, constructed, context-specific element.
#[must_use]
pub fn explicit(number: u8, content: &[u8]) -> Vec<u8> {
    tlv(0xa0 | number, content)
}

/// Seconds since the Unix epoch as a civil UTC date and time: year, month,
/// day, hour, minute, second (H. Hinnant's days-from-civil, inverted).
#[must_use]
pub fn civil(unix: u64) -> (u64, u64, u64, u64, u64, u64) {
    let days = unix / 86_400;
    let secs = unix % 86_400;
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    (year, month, day, secs / 3600, secs % 3600 / 60, secs % 60)
}

/// The last second X.509 can name: 9999-12-31T23:59:59Z (RFC 5280,
/// 4.1.2.5, "no well-defined expiration date").
pub const LAST_SECOND: u64 = 253_402_300_799;

/// A certificate or CRL time: `UTCTime` up to 2049, `GeneralizedTime` from 2050
/// (RFC 5280, 4.1.2.5). `unix` is at most [`LAST_SECOND`].
#[must_use]
pub fn time(unix: u64) -> Vec<u8> {
    let (y, mo, d, h, mi, s) = civil(unix.min(LAST_SECOND));
    if y < 2050 {
        let text = format!("{:02}{mo:02}{d:02}{h:02}{mi:02}{s:02}Z", y % 100);
        tlv(0x17, text.as_bytes())
    } else {
        let text = format!("{y:04}{mo:02}{d:02}{h:02}{mi:02}{s:02}Z");
        tlv(0x18, text.as_bytes())
    }
}

/// `unix` as RFC 3339 in UTC, to the second.
#[must_use]
pub fn rfc3339(unix: u64) -> String {
    let (y, mo, d, h, mi, s) = civil(unix.min(LAST_SECOND));
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}
