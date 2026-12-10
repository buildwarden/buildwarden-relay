# Conformance targets

One `<name>.toml` per way to run the relay, in the target format of the
conformance harness (buildwarden-specs, `conformance/`): its `role`, the `os`
it runs on, its `launcher` and that launcher's table. buildwarden's
`tools/conformance/targets/` holds the Go relay's, as examples.

- `relay-vm.toml`: `target/conformance/relay` in vm mode, launched as a
  process, with the build link the harness gives it.
- `relay-container.toml`: the same binary in container mode, its address
  given by the launcher.
- `relay-oci.toml`: the image `buildwarden-relay:conformance`, which holds
  only that binary, in container mode.

`cargo xtask conformance build` stages the binary and builds the image;
`cargo xtask conformance run`, as root, runs every pinned suite against each
target whose `os` is the host's.
