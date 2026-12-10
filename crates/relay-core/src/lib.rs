//! The relay's logic, shared by every entry point: relay-native on the host
//! and relay-hermit on the unikernel.
//!
//! It builds on the host's stable toolchain and on Hermit's pinned nightly
//! (pins.toml), so it uses nothing newer than that nightly's rust-version and
//! no feature gate (docs/invariants.md).
//!
//! What it holds so far:
//!
//! - [`claim`]: the claim's body, read strictly and checked (`relay-claim`);
//! - [`json`], [`base64`] and [`cbor`]: the strict decoders the claim reads
//!   with.

#![forbid(unsafe_code)]

pub mod base64;
pub mod cbor;
pub mod claim;
pub mod json;
