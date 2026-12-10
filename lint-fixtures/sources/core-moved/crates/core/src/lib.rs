// A feature gate in relay-core, which sits in crates/core: only for Hermit,
// where the nightly accepts it.
#![cfg_attr(target_os = "hermit", feature(never_type))]
