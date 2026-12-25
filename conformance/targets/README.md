# Conformance targets

One `<name>.toml` per way to run the relay, in the target format of the
conformance harness (buildwarden-specs, `conformance/`): its `role`, the `os`
it runs on, its `launcher` and that launcher's table. buildwarden's
`tools/conformance/targets/` holds the Go relay's, as examples.

- `relay-vm.toml`: `target/conformance/relay` in vm mode, launched as a
  process, with the build link the harness gives it.
- `relay-container.toml`: the same binary in container mode, its address
  given by the launcher.
- `relay-host.toml`: the same binary in host mode, in the harness's sandbox:
  the harness hands it the frames link, a datagram socket, as its file
  descriptor 3.
- `relay-oci.toml`: the image `buildwarden-relay:conformance`, which holds
  only that binary, in container mode.
- `relay-appliance-x86_64.toml`, `relay-appliance-aarch64.toml`: the
  appliance (docs/running.md, "The appliance") of each architecture, booted
  by qemu with the build link the harness gives it, its build interface
  holding no address before the claim (`pre_claim_address = false`).
- `relay-appliance-aarch64-frames.toml`: aarch64's appliance on macOS
  (`darwin`), the one CI built on Linux (CONTRIBUTING.md, "The appliance"),
  under HVF and unprivileged: both NICs are on frame links,
  datagram sockets to the harness's own stacks. The guest's kernel reads the
  frames and the relay serves its interface (`kernel_interface = true`), so
  the cases for a relay that reads them itself, GUEST-4 to GUEST-7, are not
  applicable, and those for a relay on a kernel interface, GUEST-2 and DNS
  over TCP, run as on the appliance's Linux targets.
- `relay-appliance-aarch64-vz.toml`: the same image on macOS under Apple's
  Virtualization framework in place of qemu, its console `hvc0`, on the same
  links and so with the same cases not applicable. Its `runner` is the
  harness's `vzrun`, which `conformance build` compiles and signs there. The
  framework's NAT, which the vz driver uses, has a check of its own, `cargo
  xtask appliance check-vz` (CONTRIBUTING.md, "The appliance").
- `relay-appliance-x86_64-firecracker.toml`: x86_64's appliance under
  firecracker in place of qemu, on KVM alone, its files booted as they are, on
  the same links. Its `binary` is the pinned firecracker, which `conformance
  build` fetches on Linux on x86_64; `reboot=k` has firecracker exit when the
  guest resets, as `-no-reboot` has qemu.
- `relay-unikernel-x86_64.toml`, `relay-unikernel-x86_64-frames.toml`,
  `relay-unikernel-aarch64.toml`: the unikernel (docs/running.md, "The
  unikernel"), booted by qemu: on Linux with its build NIC on a kernel
  interface and, in the second, on a frame link, a datagram socket to the
  harness's own stack; on macOS (`darwin`) with both NICs on such links,
  under HVF and unprivileged.

The first four run the relay's own binary, which is for Linux only; a Mac
(`darwin`) runs targets of an image alone.

`cargo xtask conformance build` stages the binary and builds the image, where
a target of the host's system runs either, on a Mac builds `vzrun`, and on
Linux on x86_64 fetches the pinned firecracker;
`cargo xtask appliance build` builds the host architecture's appliance, which
a Mac takes from CI instead, and
`cargo xtask unikernel build` its unikernel;
`cargo xtask conformance run`, as root, runs every pinned suite but
relay-release-forms, relay-shape-linux-vm, relay-shape-hyperv-vm and
relay-shape-oci-image, which check a release and no target here, against each target whose `os` is the host's and that needs neither, naming each
target it leaves out. A target of either image runs only when asked for:
`run -target <name>` (repeatable) runs every suite against the targets named,
and `run -smoke` only the smoke cases (CONTRIBUTING.md, "Test tiers") against
the appliance, under qemu and, on x86_64, under firecracker, and, on its
kernel interface, the unikernel of the host's architecture, on Linux; on
x86_64 it then needs `/dev/kvm`. Either refuses a target that cannot run on this host, and an
image that is not built.
