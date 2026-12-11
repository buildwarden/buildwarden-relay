//! The ledger's bytes (buildwarden's `specs/build-ledger/v1.md`), written
//! with no I/O: each call returns the bytes to append to the ledger stream,
//! in order, and the one writer that owns a [`Ledger`] sends them
//! (RELAY-01).
//!
//! The header names the four hashes, `blake2b_256`, `sha256`, `sha1` and `md5`, and
//! the six schemas in the Go relay's order, and leaves `environment` out when
//! there is none (H1). Records are signed through a [`Signer`] chosen by the
//! scheme's name (design, Decision 8): `ed25519-sha512` is the one this
//! relay has; an unknown name is refused. The signing key is zeroized when
//! the ledger is dropped.

use blake2::Blake2b256;
use ed25519_dalek::Signer as _;
use md5::Md5;
use sha1::Sha1;
use sha2::{Digest as _, Sha256, Sha512};

use crate::cbor::Item;
use crate::claim::Environment;
use crate::http::Field;

/// The ledger format's version byte.
pub const VERSION: u8 = 0x01;

/// The hashes of a hash block, in order.
pub const HASHES: [&str; 4] = ["blake2b_256", "sha256", "sha1", "md5"];

/// The size of a hash block: 32 + 32 + 20 + 16 bytes.
pub const HASH_BLOCK_SIZE: usize = 100;

/// The schemas the header lists, in the Go relay's order; a record's schema
/// index is a position in it.
pub const SCHEMAS: [&str; 6] = [
    "https://github.com/buildwarden/buildwarden/schemas/v1/http-open.json",
    "https://github.com/buildwarden/buildwarden/schemas/v1/http-headers.json",
    "https://github.com/buildwarden/buildwarden/schemas/v1/http-body.json",
    "https://github.com/buildwarden/buildwarden/schemas/v1/artifact.json",
    "https://github.com/buildwarden/buildwarden/schemas/v1/redacted.json",
    "https://github.com/buildwarden/buildwarden/schemas/v1/environment.json",
];

/// The fields `http-headers` metadata leaves out, as the Go relay does
/// (bw:relay/relay.go, `standardHeaders`).
pub const STANDARD_FIELDS: [&str; 19] = [
    "Content-Length",
    "Content-Type",
    "Transfer-Encoding",
    "Connection",
    "Host",
    "Accept",
    "Accept-Encoding",
    "Accept-Language",
    "Cache-Control",
    "Date",
    "Server",
    "User-Agent",
    "Vary",
    "Etag",
    "Last-Modified",
    "If-Modified-Since",
    "If-None-Match",
    "Content-Encoding",
    "Location",
];

/// The fields whose values `http-headers` metadata writes `<redacted>`.
pub const REDACTED_FIELDS: [&str; 4] = [
    "Authorization",
    "Cookie",
    "Set-Cookie",
    "Proxy-Authorization",
];

/// The schema of a record's metadata: its index in [`SCHEMAS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Schema {
    /// `http-open`.
    HttpOpen = 0,
    /// `http-headers`.
    HttpHeaders = 1,
    /// `http-body`.
    HttpBody = 2,
    /// `artifact`.
    Artifact = 3,
    /// `environment`.
    Environment = 5,
}

/// A record's metadata: its schema and its CBOR bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    /// The schema the bytes follow.
    pub schema: Schema,
    /// The CBOR bytes.
    pub cbor: Vec<u8>,
}

impl Metadata {
    /// `http-open`: what the build asked for.
    #[must_use]
    pub fn http_open(method: &str, url: &str, protocol: &str) -> Self {
        Self::of(
            Schema::HttpOpen,
            &Item::Map(vec![
                ("method".into(), Item::Text(method.into())),
                ("url".into(), Item::Text(url.into())),
                ("protocol".into(), Item::Text(protocol.into())),
            ]),
        )
    }

    /// `http-headers`: the given fields as `[name, value]` pairs, in order.
    #[must_use]
    pub fn http_headers(fields: &[(String, String)]) -> Self {
        let pairs = fields
            .iter()
            .map(|(n, v)| Item::Array(vec![Item::Text(n.clone()), Item::Text(v.clone())]))
            .collect();
        Self::of(
            Schema::HttpHeaders,
            &Item::Map(vec![("headers".into(), Item::Array(pairs))]),
        )
    }

    /// `http-headers` of a head's fields, as the Go relay records them: in
    /// wire order, the fields of [`STANDARD_FIELDS`] left out, and the
    /// values of [`REDACTED_FIELDS`] written `<redacted>`. A value that is
    /// not UTF-8 is written with each bad sequence replaced by U+FFFD.
    #[must_use]
    pub fn http_headers_of(fields: &[Field]) -> Self {
        let named = |list: &[&str], name: &str| list.iter().any(|n| n.eq_ignore_ascii_case(name));
        let pairs: Vec<(String, String)> = fields
            .iter()
            .filter(|f| !named(&STANDARD_FIELDS, &f.name))
            .map(|f| {
                let value = if named(&REDACTED_FIELDS, &f.name) {
                    "<redacted>".to_owned()
                } else {
                    String::from_utf8_lossy(&f.value).into_owned()
                };
                (f.name.clone(), value)
            })
            .collect();
        Self::http_headers(&pairs)
    }

    /// `http-body`, with a response's status or none for a request's body.
    #[must_use]
    pub fn http_body(status: Option<u16>) -> Self {
        let entries = status
            .map(|s| ("status".to_owned(), Item::Int(i64::from(s))))
            .into_iter()
            .collect();
        Self::of(Schema::HttpBody, &Item::Map(entries))
    }

    /// `artifact`: its name, and an empty context.
    #[must_use]
    pub fn artifact(name: &str) -> Self {
        Self::of(
            Schema::Artifact,
            &Item::Map(vec![
                ("name".into(), Item::Text(name.into())),
                ("context".into(), Item::Map(Vec::new())),
            ]),
        )
    }

    fn of(schema: Schema, item: &Item) -> Self {
        Self {
            schema,
            cbor: item.encode(),
        }
    }
}

/// The four hashes of a payload, fed as it streams.
#[derive(Clone, Debug, Default)]
pub struct Hasher {
    blake2b: Blake2b256,
    sha256: Sha256,
    sha1: Sha1,
    md5: Md5,
    len: u64,
}

impl Hasher {
    /// A hasher of nothing yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds `bytes`.
    pub fn update(&mut self, bytes: &[u8]) {
        self.blake2b.update(bytes);
        self.sha256.update(bytes);
        self.sha1.update(bytes);
        self.md5.update(bytes);
        self.len += bytes.len() as u64;
    }

    /// How many bytes were fed.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether nothing was fed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The hash block: the four digests, concatenated in [`HASHES`]' order.
    #[must_use]
    pub fn finish(self) -> [u8; HASH_BLOCK_SIZE] {
        let mut block = [0u8; HASH_BLOCK_SIZE];
        block[..32].copy_from_slice(&self.blake2b.finalize());
        block[32..64].copy_from_slice(&self.sha256.finalize());
        block[64..84].copy_from_slice(&self.sha1.finalize());
        block[84..].copy_from_slice(&self.md5.finalize());
        block
    }
}

/// The hash block of `bytes`.
#[must_use]
pub fn hash_block(bytes: &[u8]) -> [u8; HASH_BLOCK_SIZE] {
    let mut hasher = Hasher::new();
    hasher.update(bytes);
    hasher.finish()
}

/// A ledger signature scheme.
pub trait Signer: Send {
    /// The scheme's name, as the header carries it.
    fn scheme(&self) -> &'static str;
    /// The public key's bytes.
    fn public_key(&self) -> Vec<u8>;
    /// The size of every signature.
    fn signature_size(&self) -> usize;
    /// Signs a record's signature input.
    fn sign(&self, input: &[u8]) -> Vec<u8>;
}

/// `ed25519-sha512`: Ed25519 over the SHA-512 digest of the input.
struct Ed25519Sha512(ed25519_dalek::SigningKey);

impl Signer for Ed25519Sha512 {
    fn scheme(&self) -> &'static str {
        "ed25519-sha512"
    }

    fn public_key(&self) -> Vec<u8> {
        self.0.verifying_key().to_bytes().to_vec()
    }

    fn signature_size(&self) -> usize {
        ed25519_dalek::SIGNATURE_LENGTH
    }

    fn sign(&self, input: &[u8]) -> Vec<u8> {
        let digest = Sha512::digest(input);
        self.0.sign(&digest).to_bytes().to_vec()
    }
}

/// The signer of the scheme named `scheme`, its key made from `seed`, 32
/// bytes from a seeded random source.
///
/// # Errors
///
/// The refusal, naming the scheme, when this relay has no such scheme.
pub fn signer(scheme: &str, seed: &[u8; 32]) -> Result<Box<dyn Signer>, String> {
    match scheme {
        "ed25519-sha512" => Ok(Box::new(Ed25519Sha512(
            ed25519_dalek::SigningKey::from_bytes(seed),
        ))),
        other => Err(format!("no ledger signature scheme \"{other}\"")),
    }
}

/// A payload's size and identity: its size is positive into the build,
/// negative out of it, 0 for none (whose hash block is left out).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Payload {
    /// The signed size.
    pub size: i64,
    /// The hash block.
    pub hash: [u8; HASH_BLOCK_SIZE],
}

impl Payload {
    /// No payload.
    pub const NONE: Self = Self {
        size: 0,
        hash: [0; HASH_BLOCK_SIZE],
    };

    /// A payload into the build (`in`), from its hasher.
    #[must_use]
    pub fn inbound(hasher: Hasher) -> Self {
        Self::of(hasher, 1)
    }

    /// A payload out of the build (`out`), from its hasher.
    #[must_use]
    pub fn outbound(hasher: Hasher) -> Self {
        Self::of(hasher, -1)
    }

    fn of(hasher: Hasher, sign: i64) -> Self {
        let size = i64::try_from(hasher.len()).unwrap_or(i64::MAX);
        if size == 0 {
            return Self::NONE;
        }
        Self {
            size: sign * size,
            hash: hasher.finish(),
        }
    }
}

/// How a record after an open ends or continues its channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// More of an open channel.
    Checkpoint = 0x02,
    /// Closes the channel.
    Close = 0x03,
    /// Closes the channel, its payload a build artifact.
    Artifact = 0x04,
}

/// An open channel: its open record's signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Channel(Vec<u8>);

/// A ledger being written.
pub struct Ledger {
    signer: Box<dyn Signer>,
    prev: Vec<u8>,
}

impl Ledger {
    /// Starts a ledger signed by `signer`: the ledger and its header's
    /// bytes. `environment` is the environment's type when the ledger will
    /// have an environment record.
    #[must_use]
    pub fn start(signer: Box<dyn Signer>, environment: Option<&str>) -> (Self, Vec<u8>) {
        let scheme = signer.scheme();
        let key = signer.public_key();
        let mut out = b"BLDL".to_vec();
        out.push(VERSION);
        out.extend_from_slice(scheme.as_bytes());
        out.push(0);
        for n in [signer.signature_size(), HASH_BLOCK_SIZE, key.len()] {
            out.extend_from_slice(&u16::try_from(n).unwrap_or(u16::MAX).to_be_bytes());
        }
        out.extend_from_slice(&key);
        let sig = signer.sign(&out);
        out.extend_from_slice(&sig);
        let mut meta = vec![
            (
                "hashes".to_owned(),
                Item::Array(HASHES.iter().map(|h| Item::Text((*h).into())).collect()),
            ),
            (
                "schemas".to_owned(),
                Item::Array(SCHEMAS.iter().map(|s| Item::Text((*s).into())).collect()),
            ),
        ];
        if let Some(kind) = environment {
            meta.push((
                "environment".into(),
                Item::Map(vec![("type".into(), Item::Text(kind.into()))]),
            ));
        }
        let meta = Item::Map(meta).encode();
        out.extend_from_slice(&u32::try_from(meta.len()).unwrap_or(u32::MAX).to_be_bytes());
        out.extend_from_slice(&meta);
        (Self { signer, prev: sig }, out)
    }

    /// The public key, as the claim's reply gives it (CLAIM-33).
    #[must_use]
    pub fn public_key(&self) -> Vec<u8> {
        self.signer.public_key()
    }

    /// Opens a channel: the channel and the open record's bytes.
    pub fn open(&mut self, meta: Option<&Metadata>) -> (Channel, Vec<u8>) {
        let mut input = vec![0x01];
        input.extend_from_slice(&self.prev);
        input.extend_from_slice(&0i64.to_be_bytes());
        let sig = self.signer.sign(&input);
        let mut out = input;
        out.extend_from_slice(&sig);
        push_meta(&mut out, meta);
        self.prev.clone_from(&sig);
        (Channel(sig), out)
    }

    /// A checkpoint, close or artifact record on `channel`: its bytes.
    pub fn record(
        &mut self,
        kind: Kind,
        channel: &Channel,
        payload: &Payload,
        meta: Option<&Metadata>,
    ) -> Vec<u8> {
        let mut input = vec![kind as u8];
        input.extend_from_slice(&self.prev);
        input.extend_from_slice(&channel.0);
        input.extend_from_slice(&payload.size.to_be_bytes());
        if payload.size != 0 {
            input.extend_from_slice(&payload.hash);
        }
        let sig = self.signer.sign(&input);
        let mut out = input;
        out.extend_from_slice(&sig);
        push_meta(&mut out, meta);
        self.prev = sig;
        out
    }

    /// The environment record (build-ledger v1, "Environment Record"): an
    /// open with `{"type": "environment"}`, then a close of the payload,
    /// outbound, with the claimant's metadata.
    pub fn environment(&mut self, environment: &Environment) -> Vec<u8> {
        let open_meta = Metadata::of(
            Schema::Environment,
            &Item::Map(vec![("type".into(), Item::Text("environment".into()))]),
        );
        let (channel, mut out) = self.open(Some(&open_meta));
        let mut hasher = Hasher::new();
        hasher.update(&environment.payload);
        let close_meta = Metadata {
            schema: Schema::Environment,
            cbor: environment.metadata.clone(),
        };
        out.extend(self.record(
            Kind::Close,
            &channel,
            &Payload::outbound(hasher),
            Some(&close_meta),
        ));
        out
    }
}

fn push_meta(out: &mut Vec<u8>, meta: Option<&Metadata>) {
    match meta {
        None => out.push(255),
        Some(meta) => {
            out.push(meta.schema as u8);
            out.extend_from_slice(
                &u32::try_from(meta.cbor.len())
                    .unwrap_or(u32::MAX)
                    .to_be_bytes(),
            );
            out.extend_from_slice(&meta.cbor);
        }
    }
}

pub mod writer;

#[cfg(test)]
mod tests;
