# Contributing

Thank you for your interest in the BuildWarden relay. This is how to set up,
check a change and send it.

## Setup

- **Rust**: install [rustup](https://rustup.rs). `rust-toolchain.toml` selects
  the host toolchain, with clippy and rustfmt, for every cargo command run in
  the repository.
- **Hermit's nightly**, with `rust-src` and clippy, which the gate uses to
  build relay-core and run clippy on relay-core and relay-hermit for the
  Hermit targets. Its channel is `pins.toml`'s `toolchains.hermit`:

  ```sh
  rustup toolchain install nightly-2026-02-01 --profile minimal --component rust-src --component clippy
  ```

- **cargo-deny**, at the version `pins.toml`'s `tools` names:

  ```sh
  cargo install --locked cargo-deny@0.22.3
  ```

- **Go**, only for the conformance hook (`cargo xtask conformance`), the
  check of a release (`cargo xtask release check`) and the parity run
  (`cargo xtask parity`), at the version the `go` line of
  `conformance/*/go.mod` and `parity/*/go.mod` names.
- **Docker**, only for the conformance hook's `oci` target, which runs the
  relay's image. The musl targets the hook builds for come with the
  toolchain: `rust-toolchain.toml` names them.

If `pins.toml` has moved since this page was written, the gate's message names
the command for the version it needs.

## Checking a change

```sh
cargo xtask gate
```

It runs, in order, and stops at the first failure, naming the step:
`check-pins`, `cargo fmt --all --check`, clippy on the workspace with
`-D warnings`, `lint-sources`, the lint fixtures, `cargo deny check`,
`cargo test --workspace`, and on the Hermit channel, for both Hermit targets,
relay-core's build and clippy with `-D warnings` on relay-core and
relay-hermit, then relay-core's tests; then relay-native's debug build for
both Linux musl targets, linked by rust-lld. A tool it lacks
is a failure that says how to install it, never a skipped step. CI runs the
same gate, the tests on Linux (x86_64 and arm64), macOS and Windows, the
conformance hook, the appliance's smoke tier and the parity run.

## Running the conformance suites

```sh
cargo xtask conformance build
sudo env "PATH=$PATH" target/debug/xtask conformance run
```

`build`, as yourself, builds the relay for the host (a static binary for its
musl triple on Linux, `aarch64-apple-darwin` on macOS), stages it at
`target/conformance/relay`, checks that it refuses each malformed launch
(FORM-29) with exit status 2 before it listens, builds the image
`buildwarden-relay:conformance` (`image/Dockerfile`) on Linux, and builds each
pinned suite; it also checks that the relay's start line gives the version it
was built as ("Releasing"). `run` needs root: the harness makes network namespaces, binds the low
ports and gives vm mode `CAP_NET_ADMIN`. It runs every suite against each
target in `conformance/targets/` whose `os` is the host's and that needs no
appliance, with no cargo, rustup or Go build in it, and names each target it
leaves out. It leaves out the relay-release-forms suite too, which checks a
release and not a running relay ("Releasing"). `run -target <name>`, repeatable, runs every suite against the
targets named, by file name without `.toml`, instead; one that cannot run on
this host is refused.

## The appliance

```sh
cargo xtask appliance build
cargo xtask conformance build
sudo env "PATH=$PATH" target/debug/xtask conformance run -smoke
```

`appliance build` (Linux, with network, `curl`, `tar`, `gzip`,
`sha256sum` and `unsquashfs` from squashfs-tools) builds the host
architecture's appliance (docs/running.md, "The appliance"): it fetches the
Alpine netboot and minirootfs tarballs and the packages `pins.toml`
`[appliance]` names into `target/appliance/cache`, checks each against its
sha256 before use, layers the packages, the kernel modules of each set
`appliance/modules` names (with those they need), `appliance/init` and the
static relay, and writes `target/appliance/<arch>/{vmlinuz,initramfs}`. A
firewall backend whose modules the kernel lacks is left out with a line that
names them; `base` lacking one, or neither backend, fails the build. Its
conformance targets (`conformance/targets/relay-appliance-<arch>.toml`)
need `qemu-system-x86_64` or `qemu-system-aarch64`; the harness uses KVM when
`/dev/kvm` opens and emulation otherwise, and says which. An appliance
target runs only when asked for: `conformance run -smoke` runs the smoke set
against the appliance of the host's architecture, and `conformance run
-target relay-appliance-<arch>` every suite against it. Either refuses an
appliance that is not built: run `cargo xtask appliance build` first.

### Test tiers

- **Smoke**, CI's `appliance` job on every pull request and trunk push,
  inside `ci-ok`: both appliances are built; x86_64, under KVM, runs a claim
  with a `build_link` and its lease (CLAIM-37), the claim without one refused
  (CLAIM-38), a proxied HTTP and an HTTPS request, and completion; aarch64,
  under emulation, runs one claim to completion. `conformance run -smoke`
  runs exactly these, with the harness's `-case`. No case checks the
  firewall's rules themselves (the build side's 80, 443 and 53 redirected to
  the relay, 8301 dropped from it; the upstream side's new flows dropped but
  8301's): the HTTP and HTTPS cases send to the relay's own address, and no
  specification rule says either yet. GUEST-57's case, which qualification
  runs, checks that the relay serves none of 53, 80, 443 and 8300 at its
  claim endpoint's address, not that the firewall drops them there.
- **Qualification**, `qualification.yml`, outside `ci-ok`: every suite in
  full against the appliance of both architectures, on a pull request
  labelled `qualify`, on a release or pre-release tag, and, from the
  default branch, weekly and on demand.

### The appliance update

`pins.toml` `[appliance]` pins one Alpine point release and its packages,
only so that a release known to carry a critical CVE can be moved past
surgically. `cargo xtask appliance update` moves them to Alpine's latest
stable release and each package's newest version in it, checking each new
sha256 by download. `cargo xtask appliance check-update <base pins.toml>
<head pins.toml> <changed files>` says whether an update's whole diff is
simple: `pins.toml` alone, its `[appliance]` tables alone, a higher point
release of the same stable branch, each package at a higher version, and
every URL Alpine's layout gives it.

From the default branch, `appliance-update.yml` runs the update weekly and
on demand and opens a pull request labelled `appliance-update` from
`appliance-update/<version>`, as a GitHub App, so that its CI runs
unattended; it brings an open update pull request behind the trunk up to
date with the REST update-branch call. When CI ends on one,
`appliance-merge.yml` runs `check-update` from the trunk's checkout, reading
the pull request's files through the API, and merges it at the head it
checked with the ruleset's merge method when CI is green and the update is
simple; otherwise it labels it `needs-review` with the reasons. Until the
program reaches `main`, the pins move by hand, in a pull request like any
other.

Setup, once, by a repository admin: create a GitHub App with contents and
pull requests write on this repository only, and install it; create the
Actions environment `appliance-update` with its deployment branches set to
the default branch alone, and add the App's id and private key to it as
the environment secrets `APPLIANCE_UPDATE_APP_ID` and
`APPLIANCE_UPDATE_APP_KEY`, never as repository secrets, which a workflow
on any pushed branch could read; and create the labels `appliance-update`,
`needs-review` and `qualify`. Until then both workflows fail, naming what
is missing.

## Releasing

A tag makes a release, and only a maintainer pushes one, one to a push:

| Tag | On | Published as |
|---|---|---|
| `vX.Y.Z-dev.N`, `vX.Y.Z-rc.N`, N from 1 | `program/componentization` | a GitHub pre-release, never marked latest |
| `vX.Y.Z` | `main` | a release |

`release.yml` refuses any other tag, a tag on another branch, and one whose
`conformance/*/go.mod` pins a specification at a commit, before it builds
anything. Then it builds the static relay for Linux on amd64 and arm64 and
the host-mode relay for macOS on arm64, each on a runner of its platform with
no cache restored, runs every suite against each, writes
`relay-release.json`, runs the relay-release-forms suite on the result, and
publishes those same files. A platform that fails fails the release. A tag is
never moved and a published release never replaced: a fault is fixed by a new
version. A run that failed is run again from the Actions page.

The version is the tag's, without its `v`: the build has it in
`RELAY_VERSION`, and the relay's start line and the manifest give it. A build
without `RELAY_VERSION` is version `dev`. `Cargo.toml` stays at `0.0.0`.

To try the workflow, label a pull request `release`: it runs everything but
the tag's checks and the publishing, and again at each push, which cancels
the run of the older head.

To release your own build of the relay, build it with a version of your own
and put each platform's binary in a directory under its name, one or more of
`relay_linux_amd64`, `relay_linux_arm64` and `relay_darwin_arm64`:

```sh
export RELAY_VERSION=0.1.0+internal.1
cargo build --locked --release -p relay-native --target x86_64-unknown-linux-musl
mkdir release
cp target/x86_64-unknown-linux-musl/release/relay release/relay_linux_amd64
cargo xtask release manifest release
cargo xtask release check release
```

`manifest` writes `release/relay-release.json` from the files, `RELAY_VERSION`
and the specifications pinned in `conformance/`. `check` needs Go, and runs
the relay-release-forms suite on the directory, or on the https base location
of a published release. On Linux it starts the host's binary in the
harness's sandbox, which needs unprivileged user namespaces or root. The
directory is then a release: serve it over https, or point a launcher at it.

## Running the parity run

```sh
cargo xtask parity build
sudo env "PATH=$PATH" target/debug/xtask parity run
```

It runs one scenario against buildwarden's Go relay and this one, validates
every record's metadata against buildwarden's schemas, and compares the two
ledgers. [`parity/README.md`](parity/README.md) says what it builds, what it
compares, and how to move the Go relay's pin.

## The invariants

Relay code uses no `unsafe`, no filesystem, no spawned process, no build
script, no API or syntax newer than Hermit's nightly compiles, and only
dependencies from crates.io that are locked, licensed and not banned.
[`docs/invariants.md`](docs/invariants.md) lists each invariant and the check
that enforces it. None has a suppression mechanism: if your change needs an
exception, it needs a design change first, so open an issue to discuss it.

## Pull requests

Work on the relay goes to the program trunk, `program/componentization`,
until BuildWarden's componentization program lands in `main`:

1. Branch from `program/componentization`.
2. Keep the change focused, with its tests, and run `cargo xtask gate`.
3. Open a pull request into `program/componentization`. The required check is
   `ci-ok`, which passes when every CI job succeeded.
4. A maintainer reviews and merges it; the trunk moves only by merged pull
   requests.

Report a bug or propose a feature in the GitHub issue tracker, with what you
ran, what you expected and what happened. Report a security issue as
[`SECURITY.md`](SECURITY.md) says, never in a public issue.

## Licensing

The relay is licensed under Apache-2.0 ([`LICENSE`](LICENSE)). Unless you say
otherwise, a contribution you submit is licensed under the same terms, as
section 5 of the license provides.
