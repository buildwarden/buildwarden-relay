//! The truststores against vectors another implementation wrote: the
//! executor's `writeJKS` (buildwarden `cmd/warden-io/jks.go`) for the JKS,
//! and the specifications' harness writer (buildwarden-specs
//! `conformance/truststore`, held to keytool and OpenSSL) for both. The
//! certificate is a fixed ECDSA P-256 CA, not before 2026-12-20T12:00:00Z.

use super::{ALIAS, MAC_ITERATIONS, PASSWORD, jks, jks_digest, mac, mac_salt, pkcs12};

/// The vector certificate's DER, in hex.
const CERT: &[&str] = &[
    "308201b030820156a00302010202012a300a06082a8648ce3d040302303e31143012060355040a130b4275696c645761",
    "7264656e312630240603550403131d4275696c6457617264656e20747275737473746f726520766563746f72301e170d",
    "3236313232303132303030305a170d3236313232313133303030305a303e31143012060355040a130b4275696c645761",
    "7264656e312630240603550403131d4275696c6457617264656e20747275737473746f726520766563746f7230593013",
    "06072a8648ce3d020106082a8648ce3d030107034200041e18532fd4754c02f3041d9c75ceb33b83ffd81ac7ce4fe882",
    "ccb1c98bc5896ea46c311c4e2ff40dd96a3653e6e45445d32dfe486eced75c7a90c6a18881c0a3a3453043300e060355",
    "1d0f0101ff04040302010630120603551d130101ff040830060101ff020100301d0603551d0e04160414c8f193e678e7",
    "62f9c4b28fc9e11a6e43d5cd792d300a06082a8648ce3d04030203480030450221008cf8b47bc4cab6de993a0ccaed3d",
    "28976f096f817e25bc4e2bfab3d81076e503022052f8f67a7fdf864df4c44042cd0a65b5fc3abdeabad968e50f8216bf",
    "817f6a36",
];

/// Its `NotBefore` in milliseconds.
const NOT_BEFORE_MS: u64 = 1_797_768_000_000;

/// The executor's `writeJKS("warden", cert, "changeit")`, in hex.
const JKS: &[&str] = &[
    "feedfeed000000020000000100000002000677617264656e000001a29352b2000005582e353039000001b4308201b030",
    "820156a00302010202012a300a06082a8648ce3d040302303e31143012060355040a130b4275696c6457617264656e31",
    "2630240603550403131d4275696c6457617264656e20747275737473746f726520766563746f72301e170d3236313232",
    "303132303030305a170d3236313232313133303030305a303e31143012060355040a130b4275696c6457617264656e31",
    "2630240603550403131d4275696c6457617264656e20747275737473746f726520766563746f723059301306072a8648",
    "ce3d020106082a8648ce3d030107034200041e18532fd4754c02f3041d9c75ceb33b83ffd81ac7ce4fe882ccb1c98bc5",
    "896ea46c311c4e2ff40dd96a3653e6e45445d32dfe486eced75c7a90c6a18881c0a3a3453043300e0603551d0f0101ff",
    "04040302010630120603551d130101ff040830060101ff020100301d0603551d0e04160414c8f193e678e762f9c4b28f",
    "c9e11a6e43d5cd792d300a06082a8648ce3d04030203480030450221008cf8b47bc4cab6de993a0ccaed3d28976f096f",
    "817e25bc4e2bfab3d81076e503022052f8f67a7fdf864df4c44042cd0a65b5fc3abdeabad968e50f8216bf817f6a3689",
    "1692cbef169ca713cc18303a5efbfffa3ba0f3",
];

/// The harness's `truststore.PKCS12(cert)`, in hex.
const PKCS12: &[&str] = &[
    "3082029e0201033082024a06092a864886f70d010701a082023b04820237308202333082022f06092a864886f70d0107",
    "01a08202200482021c3082021830820214060b2a864886f70d010c0a0103a08201cc308201c8060a2a864886f70d0109",
    "1601a08201b8048201b4308201b030820156a00302010202012a300a06082a8648ce3d040302303e3114301206035504",
    "0a130b4275696c6457617264656e312630240603550403131d4275696c6457617264656e20747275737473746f726520",
    "766563746f72301e170d3236313232303132303030305a170d3236313232313133303030305a303e3114301206035504",
    "0a130b4275696c6457617264656e312630240603550403131d4275696c6457617264656e20747275737473746f726520",
    "766563746f723059301306072a8648ce3d020106082a8648ce3d030107034200041e18532fd4754c02f3041d9c75ceb3",
    "3b83ffd81ac7ce4fe882ccb1c98bc5896ea46c311c4e2ff40dd96a3653e6e45445d32dfe486eced75c7a90c6a18881c0",
    "a3a3453043300e0603551d0f0101ff04040302010630120603551d130101ff040830060101ff020100301d0603551d0e",
    "04160414c8f193e678e762f9c4b28fc9e11a6e43d5cd792d300a06082a8648ce3d04030203480030450221008cf8b47b",
    "c4cab6de993a0ccaed3d28976f096f817e25bc4e2bfab3d81076e503022052f8f67a7fdf864df4c44042cd0a65b5fc3a",
    "bdeabad968e50f8216bf817f6a3631353016060c6086480186f966adca7b010131060604551d2500301b06092a864886",
    "f70d010914310e1e0c00770061007200640065006e304b302f300b060960864801650304020104205c5f381b9f991734",
    "1d5a60c5f13ea3ef24099632b990f9eaf24d9ad45d173ada0414638efad922b0bc379d64a3b1de1daa0774b7a1ac0202",
    "2710",
];

fn unhex(parts: &[&str]) -> Vec<u8> {
    let text = parts.concat();
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn jks_is_the_executors() {
    let cert = unhex(CERT);
    assert_eq!(jks(&cert, NOT_BEFORE_MS).unwrap(), unhex(JKS));
}

#[test]
fn jks_digest_holds_under_the_password_alone() {
    let store = jks(&unhex(CERT), NOT_BEFORE_MS).unwrap();
    let (body, digest) = store.split_at(store.len() - 20);
    assert_eq!(digest, jks_digest(body, PASSWORD));
    assert_ne!(digest, jks_digest(body, "wrong"));
    // The alias follows magic, version, count and tag, after its length.
    assert_eq!(&store[18..18 + ALIAS.len()], ALIAS.as_bytes());
}

#[test]
fn pkcs12_is_the_harness_writers() {
    assert_eq!(pkcs12(&unhex(CERT)), unhex(PKCS12));
}

#[test]
fn pkcs12_is_the_same_for_the_same_certificate_and_differs_for_another() {
    let cert = unhex(CERT);
    assert_eq!(pkcs12(&cert), pkcs12(&cert));
    let mut other = cert.clone();
    let last = other.len() - 1;
    other[last] ^= 1;
    assert_ne!(pkcs12(&other), pkcs12(&cert));
}

/// The store carries the certificate's salt, and the MAC changes with the
/// password, so a reader with another password refuses the store.
#[test]
fn pkcs12_mac_is_keyed_by_the_password_and_salted_by_the_certificate() {
    let cert = unhex(CERT);
    let store = pkcs12(&cert);
    let salt = mac_salt(&cert);
    assert!(store.windows(salt.len()).any(|w| w == salt));
    let content = b"any content";
    assert_ne!(
        mac(content, PASSWORD, &salt, MAC_ITERATIONS),
        mac(content, "wrong", &salt, MAC_ITERATIONS)
    );
}
