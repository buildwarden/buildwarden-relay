// An `expect` of a held lint inside `cfg_attr`, on the Hermit branch only.
#![cfg_attr(target_os = "hermit", expect(clippy::disallowed_types))]
