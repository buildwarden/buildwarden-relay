// A feature gate in relay-core, which sits in crates/core: inside a
// `cfg_attr`, for a system the host is not.
#![cfg_attr(windows, feature(never_type))]
