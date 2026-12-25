# buildwarden-relay

The relay of [BuildWarden](https://github.com/buildwarden/buildwarden),
rewritten in Rust. BuildWarden runs a build in an isolated environment whose
only network path is the relay: it records every byte the build receives to a
signed, tamper-evident ledger, and streams all of its outputs to a host-side
collector. This repository ships it as a native binary for Linux, and
will as a Hermit unikernel.

**Status:** `relay-core` holds the relay's behaviour over the kernel's network
path: the claim, the ledger, the proxy and its TLS interception, the reserved
hosts, the control plane, DNS and DHCP. `relay-native` serves it on Linux in
vm and container mode and in host mode, and `relay-hermit` as a unikernel
under qemu, which is not released; its OCI image runs the binary in
container mode. Until the Rust relay replaces it, BuildWarden's
relay is the Go relay in
[buildwarden/buildwarden](https://github.com/buildwarden/buildwarden). The
work is a milestone of BuildWarden's componentization program, whose design is
`docs/program/componentization.md` in
[buildwarden/buildwarden-ai-workflow](https://github.com/buildwarden/buildwarden-ai-workflow)
(Track R).

## Releases

[Releases](https://github.com/buildwarden/buildwarden-relay/releases) carry the
relay as one file for each platform, `relay_linux_amd64` and
`relay_linux_arm64` (static; host, container and vm mode); the relay in a
minimal Linux VM for each, the shape `linux-vm/v1`, as
`linux-vm_<arch>_kernel`, `linux-vm_<arch>_initramfs` and
`linux-vm_<arch>_contents.json` (docs/running.md, "The appliance"); for amd64
that VM as a disk Hyper-V boots, the shape `hyperv-vm/v1`, as
`hyperv-vm_amd64_disk.vhdx` and `hyperv-vm_amd64_contents.json` (docs/running.md,
"The Hyper-V variant"); the image of that binary alone, the shape
`oci-image/v1`, as `oci-image_<arch>.tar`, pushed too as
`ghcr.io/buildwarden/relay:<tag>` for both architectures (docs/running.md,
"The image"); and
`relay-release.json`, which gives their sizes and digests and the specifications they implement, in the form of
buildwarden-specs' `relay-release-forms`. The images' kernel is Alpine's, under
GPLv2, and the disk's boot stub is systemd's, under the LGPL: a release's notes
say where the source of each is, and offer it. A release's base location is
`https://github.com/buildwarden/buildwarden-relay/releases/download/<tag>/`.
Until the program lands in `main`, each is a pre-release.
[`CONTRIBUTING.md`](CONTRIBUTING.md), "Releasing", says how one is made, and how
to make one of your own build.

## Running the relay

On Linux, the only system it runs on, as root or with the low ports and, in vm
mode, `CAP_NET_ADMIN`:

```sh
WARDEN_CLAIM_TOKEN=<token> relay --mode=vm --claim-addr=<address>:<port> --build-if=<name>
WARDEN_CLAIM_TOKEN=<token> relay --mode=container --claim-addr=<address>:<port> --build-if=<name>
```

The relay then waits for its claim. The appliance, a kernel and an
initramfs that qemu boots with the relay as its one service and no other
program but its init, is built by `cargo xtask appliance build`; docs/running.md, "The appliance", has its boot
keys, NICs, firewall and console. The unikernel, which qemu boots with no
Linux under the relay, is built by `cargo xtask unikernel build`;
docs/running.md, "The unikernel", has its command line and console. [`docs/running.md`](docs/running.md)
has the launch, its refusals, the exit statuses, the log, the ports and the
replies the relay words itself.

## Layout

| Path | What |
|---|---|
| `crates/relay-core` | The relay's logic, shared by every form. Builds on the host's stable toolchain and on Hermit's pinned nightly. |
| `crates/relay-native` | The relay as a native binary, `relay`. |
| `crates/relay-hermit` | The relay as a Hermit unikernel, for `x86_64-unknown-hermit` and `aarch64-unknown-hermit`. |
| `xtask` | The gate and its checks: `cargo xtask <command>`. |
| `lint-fixtures` | One case per forbidden thing, each required to fail with its own lint. |
| `conformance` | The seam specifications' suites the relay is held to ([`conformance/README.md`](conformance/README.md)). |
| `appliance` | The appliance: its init (`appliance/init`, a workspace member), its firewall in nft's words (`firewall.nft`), the kernel modules it loads (`modules`) and what a release says of the source of its kernel (`source-offer.txt`) and of its Hyper-V disk's boot stub (`stub-source-offer.txt`); `cargo xtask appliance` builds it from `pins.toml` `[appliance]`, and checks it. |
| `parity` | The differential run against the Go relay, and its schema check ([`parity/README.md`](parity/README.md)). |
| `bench` | The throughput of the relay's forms, side by side ([`bench/README.md`](bench/README.md)). |
| `pins.toml` | The toolchains, the Hermit forks, the tool versions, the Go relay's commit and the appliance's Alpine release. |
| `spike` | The VZ spike (M0), outside the workspace. |

## Building and checking

With [rustup](https://rustup.rs) installed, `rust-toolchain.toml` selects the
host toolchain:

```sh
cargo build --locked
cargo xtask gate
```

`cargo xtask gate` runs every check, in order, and stops at the first failure.
It needs Hermit's nightly and cargo-deny at the versions `pins.toml` names; if
either is missing it fails and prints the command that installs it.
[`CONTRIBUTING.md`](CONTRIBUTING.md) has the setup, and
[`docs/invariants.md`](docs/invariants.md) says what each check enforces.

## Security

See [`SECURITY.md`](SECURITY.md) to report a vulnerability.

## License

Apache-2.0: see [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE).
