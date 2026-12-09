//! The relay's logic, shared by every entry point: relay-native on the host
//! and relay-hermit on the unikernel. It holds no behaviour yet.
//!
//! It builds on the host's stable toolchain and on Hermit's pinned nightly
//! (pins.toml), so it uses nothing newer than that nightly's rust-version and
//! no feature gate (docs/invariants.md).

#![forbid(unsafe_code)]
