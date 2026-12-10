# Conformance targets

One `<name>.toml` per way to run the relay, in the target format of the
conformance harness (buildwarden-specs, `conformance/`): its `role`, the `os`
it runs on, its `launcher` and that launcher's table. buildwarden's
`tools/conformance/targets/` holds the Go relay's, as examples.

There is none yet: the relay has no behaviour to run a suite against. M2
adds the first, and `cargo xtask conformance` then runs every pinned suite
against it.
