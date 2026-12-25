// An `expect` of a held lint inside `cfg_attr`, on a branch the host does not build.
#![cfg_attr(windows, expect(clippy::disallowed_types))]
