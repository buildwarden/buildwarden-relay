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
- `relay-appliance-x86_64.toml`, `relay-appliance-aarch64.toml`: the
  appliance (docs/running.md, "The appliance") of each architecture, booted
  by qemu with the build link the harness gives it, its build interface
  holding no address before the claim (`pre_claim_address = false`).

`cargo xtask conformance build` stages the binary and builds the image;
`cargo xtask appliance build` builds the host architecture's appliance;
`cargo xtask conformance run`, as root, runs every pinned suite against each
target whose `os` is the host's, leaving out, with a line that says so, an
appliance of another architecture or one not built. `run -smoke` runs only
the appliance of the host's architecture, and only the smoke cases
(CONTRIBUTING.md, "Test tiers").
