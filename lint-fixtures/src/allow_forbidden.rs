//! An `allow` of each of the nine clippy lints relay-core forbids, as a raw
//! identifier, which the source scan once missed. This crate has relay-core's
//! `[lints]` table, which check-pins holds to relay-core's: each `allow` must
//! be error E0453, so that no form of `allow`, scanned or not, lowers one in
//! relay-core.

#[r#allow(clippy::incompatible_msrv)]
pub fn incompatible_msrv() {}

#[r#allow(clippy::disallowed_types)]
pub fn disallowed_types() {}

#[r#allow(clippy::disallowed_methods)]
pub fn disallowed_methods() {}

#[r#allow(clippy::unwrap_used)]
pub fn unwrap_used() {}

#[r#allow(clippy::expect_used)]
pub fn expect_used() {}

#[r#allow(clippy::panic)]
pub fn panic() {}

#[r#allow(clippy::todo)]
pub fn todo() {}

#[r#allow(clippy::unimplemented)]
pub fn unimplemented() {}

#[r#allow(clippy::dbg_macro)]
pub fn dbg_macro() {}
