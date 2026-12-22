# Conformance targets

One `<name>.toml` per way to run the relay, in the target format of the
conformance harness (buildwarden-specs, `conformance/`): its `role`, the `os`
it runs on, its `launcher` and that launcher's table. buildwarden's
`tools/conformance/targets/` holds the Go relay's, as examples.

- `relay-vm.toml`: `target/conformance/relay` in vm mode, launched as a
  process, with the build link the harness gives it.
- `relay-container.toml`: the same binary in container mode, its address
  given by the launcher.
- `relay-host.toml`: the same binary in host mode, on Linux and macOS
  (`darwin`): the harness hands it the frames link, a datagram socket, as
  its file descriptor 3. On Linux it runs in the harness's sandbox; on
  macOS as a process of the host, unprivileged, its upstream at the
  documentation addresses the test machine holds as `lo0` aliases, with
  `pf` redirecting their ports 53, 80 and 443 to the ports the harness's
  servers bind unprivileged; root sets both up once as the machine's
  provisioning (buildwarden-specs' conformance README gives the command
  and a launchd job).
- `relay-oci.toml`: the image `buildwarden-relay:conformance`, which holds
  only that binary, in container mode.
- `relay-appliance-x86_64.toml`, `relay-appliance-aarch64.toml`: the
  appliance (docs/running.md, "The appliance") of each architecture, booted
  by qemu with the build link the harness gives it, its build interface
  holding no address before the claim (`pre_claim_address = false`).

`cargo xtask conformance build` stages the binary and builds the image;
`cargo xtask appliance build` builds the host architecture's appliance;
`cargo xtask conformance run`, as root, runs every pinned suite but
relay-release-forms, which checks a release and no target here, against each
target whose `os` is the host's and that needs no appliance, naming each
target it leaves out. An appliance target runs only when asked for:
`run -target <name>` (repeatable) runs every suite against the targets named,
and `run -smoke` only the smoke cases (CONTRIBUTING.md, "Test tiers") against
the appliance of the host's architecture. Either refuses a target that
cannot run on this host, and an appliance that is not built.
