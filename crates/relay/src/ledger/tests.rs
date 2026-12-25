use ed25519_dalek::{Signature, Verifier as _, VerifyingKey};
use sha2::{Digest as _, Sha512};

use super::{HASH_BLOCK_SIZE, Hasher, Kind, Ledger, Metadata, Payload, Schema, signer};
use crate::cbor::check_map;
use crate::claim::Environment;

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

#[test]
fn hash_blocks_match_known_vectors() {
    let mut whole = Hasher::new();
    whole.update(b"abc");
    let block = whole.finish();
    assert_eq!(
        hex(&block[..32]),
        "bddd813c634239723171ef3fee98579b94964e3bb1cb3e427262c8c068d52319"
    );
    assert_eq!(
        hex(&block[32..64]),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        hex(&block[64..84]),
        "a9993e364706816aba3e25717850c26c9cd0d89d"
    );
    assert_eq!(hex(&block[84..]), "900150983cd24fb0d6963f7d28e17f72");
    let mut streamed = Hasher::new();
    streamed.update(b"a");
    streamed.update(b"bc");
    assert_eq!(streamed.len(), 3);
    assert_eq!(streamed.finish(), block);
}

#[test]
fn refuses_an_unknown_scheme() {
    assert!(signer("ed25519-sha512", &[7; 32]).is_ok());
    let refused = signer("rsa-pkcs1v15-sha512", &[7; 32]).err().unwrap();
    assert_eq!(
        refused,
        "no ledger signature scheme \"rsa-pkcs1v15-sha512\""
    );
}

/// A record read back: its type, open signature, size and metadata.
struct Read {
    kind: u8,
    size: i64,
    schema: u8,
    meta: Vec<u8>,
}

fn take<'a>(bytes: &mut &'a [u8], n: usize) -> &'a [u8] {
    let (head, rest) = bytes.split_at(n);
    *bytes = rest;
    head
}

fn verify(key: &VerifyingKey, input: &[u8], sig: &[u8]) {
    let digest = Sha512::digest(input);
    let sig = Signature::from_slice(sig).unwrap();
    key.verify(&digest, &sig).unwrap();
}

/// Reads and verifies a whole ledger as build-ledger v1 says a verifier
/// does: the header's signature, then every record's chain.
fn read_back(mut bytes: &[u8]) -> (Vec<u8>, Vec<Read>) {
    let start = bytes;
    assert_eq!(take(&mut bytes, 5), b"BLDL\x01");
    let nul = bytes.iter().position(|&b| b == 0).unwrap();
    assert_eq!(take(&mut bytes, nul + 1), b"ed25519-sha512\0");
    let sizes: Vec<usize> = (0..3)
        .map(|_| usize::from(u16::from_be_bytes(take(&mut bytes, 2).try_into().unwrap())))
        .collect();
    assert_eq!(sizes, [64, HASH_BLOCK_SIZE, 32]);
    let key = VerifyingKey::from_bytes(take(&mut bytes, 32).try_into().unwrap()).unwrap();
    let prefix = &start[..start.len() - bytes.len()];
    let mut prev = take(&mut bytes, 64).to_vec();
    verify(&key, prefix, &prev);
    let meta_len = u32::from_be_bytes(take(&mut bytes, 4).try_into().unwrap()) as usize;
    let header_meta = take(&mut bytes, meta_len).to_vec();
    let mut records = vec![Read {
        kind: 0,
        size: 0,
        schema: 0,
        meta: header_meta,
    }];
    let mut opens: Vec<Vec<u8>> = Vec::new();
    while !bytes.is_empty() {
        let kind = take(&mut bytes, 1)[0];
        let mut input = vec![kind];
        input.extend_from_slice(take(&mut bytes, 64));
        assert_eq!(input[1..], prev[..], "chain");
        if kind != 1 {
            let open = take(&mut bytes, 64).to_vec();
            assert!(opens.contains(&open), "an open signature of an open record");
            input.extend_from_slice(&open);
        }
        let size_bytes = take(&mut bytes, 8);
        input.extend_from_slice(size_bytes);
        let size = i64::from_be_bytes(size_bytes.try_into().unwrap());
        if size != 0 {
            input.extend_from_slice(take(&mut bytes, HASH_BLOCK_SIZE));
        }
        let sig = take(&mut bytes, 64).to_vec();
        verify(&key, &input, &sig);
        if kind == 1 {
            opens.push(sig.clone());
        }
        prev = sig;
        let schema = take(&mut bytes, 1)[0];
        let meta = if schema == 255 {
            Vec::new()
        } else {
            let n = u32::from_be_bytes(take(&mut bytes, 4).try_into().unwrap()) as usize;
            take(&mut bytes, n).to_vec()
        };
        records.push(Read {
            kind,
            size,
            schema,
            meta,
        });
    }
    (key.to_bytes().to_vec(), records)
}

#[test]
fn writes_a_ledger_that_verifies() {
    let (mut ledger, mut bytes) =
        Ledger::start(signer("ed25519-sha512", &[1; 32]).unwrap(), Some("t/v1"));
    let env = Environment {
        kind: "t/v1".into(),
        payload: br#"{"type":"t/v1"}"#.to_vec(),
        metadata: vec![
            0xa1, 0x64, b't', b'y', b'p', b'e', 0x64, b't', b'/', b'v', b'1',
        ],
    };
    bytes.extend(ledger.environment(&env));
    let (channel, open) = ledger.open(Some(&Metadata::http_open("GET", "http://a/", "HTTP/1.1")));
    bytes.extend(open);
    let mut head = Hasher::new();
    head.update(b"GET / HTTP/1.1\r\n\r\n");
    bytes.extend(ledger.record(
        Kind::Checkpoint,
        &channel,
        &Payload::outbound(head),
        Some(&Metadata::http_headers(&[("X-A".into(), "b".into())])),
    ));
    let mut body = Hasher::new();
    body.update(b"hello");
    bytes.extend(ledger.record(
        Kind::Close,
        &channel,
        &Payload::inbound(body),
        Some(&Metadata::http_body(Some(200))),
    ));
    let (art, open) = ledger.open(None);
    bytes.extend(open);
    bytes.extend(ledger.record(
        Kind::Artifact,
        &art,
        &Payload::NONE,
        Some(&Metadata::artifact("a")),
    ));

    let (key, records) = read_back(&bytes);
    assert_eq!(key, ledger.public_key());
    let kinds: Vec<u8> = records[1..].iter().map(|r| r.kind).collect();
    assert_eq!(kinds, [1, 3, 1, 2, 3, 1, 4]);
    let sizes: Vec<i64> = records[1..].iter().map(|r| r.size).collect();
    assert_eq!(
        sizes,
        [
            0,
            -i64::try_from(env.payload.len()).unwrap(),
            0,
            -18,
            5,
            0,
            0
        ]
    );
    let schemas: Vec<u8> = records[1..].iter().map(|r| r.schema).collect();
    assert_eq!(schemas, [5, 5, 0, 1, 2, 255, 3]);
    assert_eq!(records[2].meta, env.metadata);
    for r in &records {
        if !r.meta.is_empty() {
            assert_eq!(check_map(&r.meta), Ok(()));
        }
    }
}

#[test]
fn writes_the_header_metadata() {
    let (_, bytes) = Ledger::start(signer("ed25519-sha512", &[2; 32]).unwrap(), None);
    let (_, records) = read_back(&bytes);
    let meta = &records[0].meta;
    assert_eq!(check_map(meta), Ok(()));
    // Two keys, no environment (H1).
    assert_eq!(meta[0], 0xa2);
    let text = String::from_utf8_lossy(meta);
    assert!(text.contains("hashes") && text.contains("blake2b_256") && text.contains("md5"));
    assert!(text.contains("schemas/v1/environment.json"));
    assert!(!text.contains("environment\u{0}") && !text.contains("kenvironment"));
    let (_, bytes) = Ledger::start(
        signer("ed25519-sha512", &[2; 32]).unwrap(),
        Some("oci-image/v1"),
    );
    let (_, records) = read_back(&bytes);
    assert_eq!(records[0].meta[0], 0xa3);
    assert!(String::from_utf8_lossy(&records[0].meta).contains("oci-image/v1"));
}

#[test]
fn metadata_follows_its_schema() {
    assert_eq!(Metadata::http_body(None).cbor, [0xa0]);
    assert_eq!(Metadata::http_body(Some(502)).schema, Schema::HttpBody);
    assert_eq!(
        Metadata::http_body(Some(200)).cbor,
        [0xa1, 0x66, b's', b't', b'a', b't', b'u', b's', 0x18, 200]
    );
}

#[test]
fn headers_metadata_leaves_out_and_redacts_as_go_does() {
    let field = |n: &str, v: &[u8]| crate::http::Field {
        name: n.into(),
        value: v.to_vec(),
    };
    let meta = Metadata::http_headers_of(&[
        field("host", b"a"),
        field("X-B", b"1"),
        field("authorization", b"Bearer t"),
        field("Content-TYPE", b"text/plain"),
        field("x-a", b"\xff2"),
        field("Cookie", b"c=1"),
        field("X-B", b"3"),
    ]);
    let want = Metadata::http_headers(&[
        ("X-B".into(), "1".into()),
        ("authorization".into(), "<redacted>".into()),
        ("x-a".into(), "\u{fffd}2".into()),
        ("Cookie".into(), "<redacted>".into()),
        ("X-B".into(), "3".into()),
    ]);
    assert_eq!(meta, want);
    assert_eq!(
        Metadata::http_headers_of(&[]).cbor,
        [0xa1, 0x67, b'h', b'e', b'a', b'd', b'e', b'r', b's', 0x80]
    );
}
