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

- **The unikernel's toolchains**, only for `cargo xtask unikernel build`:
  Hermit's nightly with `llvm-tools` as well, and the loader's nightly,
  `pins.toml`'s `toolchains.hermit-loader`:

  ```sh
  rustup toolchain install nightly-2026-02-01 --profile minimal --component rust-src --component llvm-tools
  rustup toolchain install nightly-2026-08-15 --profile minimal --component rust-src --component llvm-tools
  ```

- **cargo-deny**, at the version `pins.toml`'s `tools` names:

  ```sh
  cargo install --locked cargo-deny@0.22.3
  ```

- **Go**, only for the conformance hook (`cargo xtask conformance`), the
  check of a release (`cargo xtask release check`), the parity run (`cargo
  xtask parity`) and the throughput table (`cargo xtask bench`), at the
  version the `go` line of `conformance/*/go.mod`, `parity/*/go.mod` and
  `bench/go.mod` names.
- **Docker**, only for the conformance hook's `oci` target, which runs the
  relay's image. The musl targets the hook builds for come with the
  toolchain: `rust-toolchain.toml` names them, and the Mac's, which the gate
  checks xtask for.

- **Xcode's command line tools**, only on a Mac and for the conformance hook,
  which compiles the program that starts a VM under Apple's Virtualization
  framework: `xcode-select --install`.

The relay runs on Linux only, and no relay is built for a Mac. A Mac is still
for testing the image built on Linux ("The appliance"), so `cargo xtask` runs
there too.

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
relay-hermit, then relay-core's tests; then the debug build of relay-native
and the appliance's init for both Linux musl targets, linked by rust-lld;
then a compile check of xtask for `aarch64-apple-darwin`, since no CI job runs
on a Mac. A tool or a target it lacks is a failure that says how to install it,
never a skipped step. CI runs the same gate, the tests on Linux (x86_64 and arm64) and Windows, the
conformance hook, the smoke tier of the appliance and the unikernel, and the
parity run.

## Running the conformance suites

```sh
cargo xtask conformance build
sudo env "PATH=$PATH" target/debug/xtask conformance run
```

`build`, as yourself, builds the relay for the host (a static binary for its
musl triple), stages it at `target/conformance/relay`, checks that it refuses each malformed launch
(FORM-29) with exit status 2 before it listens, builds the image
`buildwarden-relay:conformance` (`image/Dockerfile`), and builds each
pinned suite; it also checks that the relay's start line gives the version it
was built as ("Releasing"). Where no target of the system runs the relay's
binary, as on a Mac, it builds the suites alone and says so. On a Mac it also
compiles the harness's `vzrun` with `swiftc` and signs it with `codesign`, ad
hoc, with the entitlement Apple's Virtualization framework asks for: it needs
no certificate and no sudo. On Linux on x86_64 it also fetches the firecracker
`pins.toml` `[firecracker]` names, the first time with the network, checks
the archive's sha256 before it opens it, and writes the program to
`target/conformance/bin/firecracker`; an archive with another sha256 is
removed and refused.

`run` needs root: the harness makes network namespaces, binds the low ports and
gives vm mode `CAP_NET_ADMIN`. It runs every suite against each target in
`conformance/targets/` whose `os` is the host's and that needs no appliance or
unikernel, with no cargo, rustup or Go build in it, and names each target it
leaves out. It leaves out the relay-release-forms, relay-shape-linux-vm,
relay-shape-hyperv-vm and relay-shape-oci-image suites too, which check a
release and not a running relay ("Releasing"). `run -target <name>`, repeatable, runs every suite against the
targets named, by file name without `.toml`, instead; one that cannot run on
this host is refused. On a Mac every target is an image's, so `run` there needs
no root and fails unless one is named:

```sh
cargo xtask conformance build
target/debug/xtask conformance run -target relay-appliance-aarch64-frames
target/debug/xtask conformance run -target relay-appliance-aarch64-vz
```

The first boots the appliance with qemu, the second under Apple's
Virtualization framework.

## The appliance

On x86_64, `-smoke` runs against the unikernel too (below), so build both,
and against the appliance under firecracker as well as qemu, so it needs
`/dev/kvm` there: without it the firecracker target fails with the launcher's
refusal.

```sh
cargo xtask appliance build
cargo xtask unikernel build        # on x86_64
cargo xtask conformance build
sudo env "PATH=$PATH" target/debug/xtask conformance run -smoke
```

`appliance build [-arch x86_64|aarch64]` (Linux and macOS, with network,
`curl`, `tar`, `gzip` and `unsquashfs`: `apt-get install squashfs-tools`, on
macOS `brew install squashfs`) builds the appliance (docs/running.md, "The
appliance"), by default the host architecture's: it fetches the Alpine
netboot tarball `pins.toml` `[appliance.<arch>]` names into
`target/appliance/cache`, checks it against its sha256 before use, takes
from it the kernel and the modules `appliance/modules` names with those they
need, builds `appliance/init` and the static relay, and writes
`target/appliance/<arch>/{vmlinuz,initramfs,manifest.json}`. A module the
kernel neither has nor builds in fails the build, and so does a kernel of
another version than the one whose source `pins.toml` pins beside the tarball
("The appliance update").

An image is built once per architecture, on Linux, and that one is tested on
every platform. CI's `appliance` job keeps the one that passed `appliance
check` for 14 days, as the artifact `appliance-<arch>` of the run, built from
the run's head commit itself (every other job of a pull request takes its merge
with the trunk). A Mac takes aarch64's, at the pushed commit it tests:

```sh
run=$(gh run list -w ci.yml -c "$(git rev-parse HEAD)" -L 1 --json databaseId -q '.[0].databaseId')
rm -rf target/appliance/aarch64
gh run download "$run" -n appliance-aarch64 -D target/appliance/aarch64
cargo xtask appliance check
```

Building it there instead is optional, and only that needs `unsquashfs`. Two
machines' builds of one commit can differ in the relay and the init: both hold
the path of the builder's cargo directory, and another architecture's are
linked by another linker than the host's own. So an image is identified by the
sha256 of its `manifest.json`, which `check` prints in the run's log and on
the Mac alike, and not by building it again.

Two checks hold what the conformance suites do not see:

```sh
cargo xtask appliance check
sudo env "PATH=$PATH" target/debug/xtask appliance check-firewall
```

`check` (Linux and macOS, unprivileged, with qemu) first holds the files in
`target/appliance/<arch>/`, for the host's architecture, to the
`manifest.json` beside them: one that is missing or is not the file described
is refused by name, and nothing is booted. Then it boots the appliance on
qemu's user network and requires a DHCP lease
and an answer on the claim port, the power off when the relay exits 1, and
the stop and the power off with no DHCP server and with no claim token, and
on x86_64 the stop and the reset with no claim token and no ACPI, so no
power-off (`acpi=off reboot=k`), which qemu's `-no-reboot` ends; with
no DHCP server, whose boot sends DISCOVERs for 20 s, it also requires that all
ten left by the upstream link, though it gives that link its carrier only
seconds after it is up, and that no IPv6 left by either, by qemu's captures of
both (`target/appliance/work/*.pcap`). It
uses KVM when `/dev/kvm` opens and emulation otherwise, HVF on macOS, and
says which. `check-firewall` (Linux, as root, with `nft` and `ip`) sets the
init's own rules in one network namespace and `appliance/firewall.nft` in
another and requires the kernel to have the same in both; then it probes
what they let through between a build and an upstream. A change to either is
a change to both.

On a Mac with Apple silicon a third check boots aarch64's appliance under
Apple's Virtualization framework, unprivileged, with its upstream NIC on the
framework's NAT, which the conformance suites do not use:

```sh
cargo xtask conformance build
cargo xtask appliance check-vz
```

`check-vz` holds the files to their manifest too, then requires a DHCP lease
from the NAT and an answer on the claim port from its own process, over the
Mac's network. macOS asks a permission for that, Local Network, of the program
that started it. When the VM has its lease and the last error is `no route to
host`, the check fails and names that permission: allow the program in System
Settings > Privacy & Security > Local Network, or run the check from Terminal,
which macOS exempts. A program that launchd starts may not have it. No CI job
runs on a Mac, so none runs this check or that target.

The appliance's conformance targets
(`conformance/targets/relay-appliance-<arch>.toml`, and
`relay-appliance-aarch64-frames.toml` on macOS) need `qemu-system-x86_64` or `qemu-system-aarch64`; the harness uses KVM when
`/dev/kvm` opens and emulation otherwise, HVF on macOS, and says which. `relay-appliance-aarch64-vz.toml` needs no qemu,
but the `vzrun` that `conformance build` makes, and
`relay-appliance-x86_64-firecracker.toml` the firecracker it fetches, and
`/dev/kvm`, with no emulation in its place. An
appliance target runs only when asked for: `conformance run -smoke` runs the
smoke set against the appliance of the host's architecture, on Linux, and `conformance run
-target relay-appliance-<arch>` every suite against it. Either refuses an
appliance that is not there: take CI's or run `cargo xtask appliance build`
first.

### The Hyper-V variant

```sh
cargo xtask appliance build -platform hyperv
cargo xtask appliance check -platform hyperv
```

`appliance build -platform hyperv` (Linux, x86_64 alone: `-arch aarch64` is
refused) builds the common x86_64 image, then its Hyper-V variant
(docs/running.md, "The Hyper-V variant") from the same kernel, init and relay,
with `appliance/modules-hyperv`'s modules too. It fetches the `systemd-efistub`
package `pins.toml` `[appliance.x86_64]` `efistub` names, checks its sha256,
refuses it when its own metadata names another recipe or licence than
`appliance/stub-source-offer.txt` does, or no commit of the recipe, takes its
stub alone, and writes
`target/appliance/x86_64-hyperv/{initramfs,BOOTX64.EFI,appliance.vhdx,manifest.json}`.
It needs no tool beyond `appliance build`'s: xtask writes the UKI, the FAT32
file system, the GPT and the fixed VHDX itself, with no time and no random
identifier in them, so the same UKI gives the same disk. Alpine keeps only a
package's newest build, so a pinned stub can stop resolving; the build then
stops and names `cargo xtask appliance update`, which moves the stub to the
newest one, with a newer Alpine release or without.

`check -platform hyperv` (Linux, unprivileged, with `qemu-system-x86_64`
and OVMF: `apt-get install ovmf`) holds the four files to the manifest,
reads the disk back (one GPT partition, one file in its FAT, the UKI's
command line, kernel and initramfs the manifest's), and boots the VHDX,
read-only, under OVMF with no CD and no NIC. With no VMBus there the
variant's first module cannot load, so it requires
`init: stopped: loading hv_utils: <error>` and the power off: the firmware,
the stub, the command line, the kernel and the init's start, on the
variant's own initramfs. The relay seed's path is the init's unit tests'.

CI's `appliance` job builds and checks the variant on its x86_64 leg, after
the common image's artifact, and keeps it as the artifact
`appliance-x86_64-hyperv`, of the run's head commit; the `images` job checks
it on the merge with the trunk. windows-hyperv boots that artifact: it
builds no image. Its `appliance.vhdx` is the hyperv driver's relay disk,
`hyperv-relay-boot.vhdx`, with the stamp `WARDEN_LINK_CHANNEL=2` beside it:

```sh
run=$(gh run list -w ci.yml -c "$(git rev-parse HEAD)" -L 1 --json databaseId -q '.[0].databaseId')
gh run download "$run" -n appliance-x86_64-hyperv -D target/appliance/x86_64-hyperv
```

### Test tiers

- **Smoke**, CI's `images` job on every pull request and trunk push,
  inside `ci-ok`: both appliances and both unikernels are built; x86_64,
  under KVM, runs against its appliance, under qemu and firecracker, and its
  unikernel a claim
  with a `build_link` and its lease (CLAIM-37), the claim without one refused
  (CLAIM-38), a proxied HTTP and an HTTPS request, and completion; aarch64,
  under emulation, runs one claim to completion against its appliance. `conformance run -smoke`
  runs exactly these, with the harness's `-case`. Both architectures run
  `appliance check` and `appliance check-firewall`, which alone checks the
  firewall's rules themselves (the build side's 80, 443 and 53 redirected to
  the relay, 8301 dropped from it; the upstream side's new flows dropped but
  8301's): the HTTP and HTTPS cases send to the relay's own address, and no
  specification rule says either yet. GUEST-57's case, which qualification
  runs, checks that the relay serves none of 53, 80, 443 and 8300 at its
  claim endpoint's address, not that the firewall drops them there.
- **Qualification**, `qualification.yml`, outside `ci-ok`: every suite in
  full against the appliance of both architectures and the x86_64
  unikernel on both its links, on a pull request
  labelled `qualify`, on a release or pre-release tag, and, from the
  default branch, weekly and on demand.

### The appliance update

`pins.toml` `[appliance]` pins one Alpine point release and its netboot tarball,
only so that a release known to carry a critical CVE can be moved past
surgically; on x86_64 also the branch's `systemd-efistub` package, of the
Hyper-V variant. Beside them it pins the version of that release's kernel
(`linux`) and the upstream files Alpine builds it from (`source`), and those it
builds the stub from (`efistub_source`), which the images' `manifest.json` and a
release's notes link with their sha256 (docs/running.md, "The kernel's source"
and "The stub's source"). `cargo xtask appliance update` moves them all to
Alpine's latest stable release: it checks the tarball against the sha256
Alpine's release file gives, and each file of the source, whose version and
sha512 it reads from Alpine's build recipe at the release's tag, by download. A
recipe that takes an upstream file it does not know is refused, since the links
and the offer may then not name all of the source. The stub moves to its
package's newest build in that release's branch, whose sha256 is its download's:
Alpine's index gives none. Its source is read from the recipe at the commit the
package's own metadata names, which the offer links too, so a build Alpine has
made since the release is taken as any other. A stub that moves with the
release is part of a simple update; one that moves alone, or changes its sha256
at the same version, is not. `cargo xtask appliance check-update <base
pins.toml> <head pins.toml> <changed files>` says whether an update's whole diff
is simple: `pins.toml` alone, its `[appliance]` tables alone, a higher point
release of the same stable branch, the URL Alpine's layout gives it, and the
URLs kernel.org's layout gives the kernel's source and systemd's tags the
stub's, each with the sha256 it had if it stays. `cargo xtask check-pins
--online`, which CI runs weekly, downloads both sources and checks them too.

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

The relay's versions start at 1.0.0: its first pre-release of that line is
`v1.0.0-dev.1`. `release.yml` refuses a tag below `v1.0.0`, since the v0 tags of
the container package, `ghcr.io/buildwarden/relay`, are the Go relay's; the
releases v0.1.0-dev.1 to dev.3 stay as they were published.

`release.yml` refuses any other tag, a tag on another branch, and one whose
`conformance/*/go.mod` pins a specification at a commit, before it builds
anything. Then it builds the static relay for Linux on amd64 and arm64, the
appliance with that binary in it, and the image of that binary alone
(`image/Dockerfile`), each on a runner of its platform with no cache restored;
runs `appliance check` and every suite against each; on amd64 builds the
Hyper-V variant with that binary too, and runs `appliance check -platform
hyperv` on it; saves the image the `oci` target's suites ran as a file; writes
`relay-release.json`, which is refused when an image holds another relay than
the binary tested; runs the relay-release-forms, relay-shape-linux-vm,
relay-shape-hyperv-vm and relay-shape-oci-image suites on the result; pushes
each image's file, by its digest, to `ghcr.io/buildwarden/relay`, and tags
there an index of the two with the release's own tag,
`ghcr.io/buildwarden/relay:<tag>`; and publishes those same files. No other
tag is pushed, `latest` included, and a tag already there is never moved: the
publish job stops unless it names exactly this release's two images, which is
what a run made again after a failure finds, and then ends as the first would
have. A platform that fails
fails the release. A tag is
never moved and a published release never replaced: a fault is fixed by a new
version. A run that failed is run again from the Actions page.

The version is the tag's, without its `v`: the build has it in
`RELAY_VERSION`, and the relay's start line and the manifest give it. A build
without `RELAY_VERSION` is version `dev`. `Cargo.toml` stays at `0.0.0`. The
unikernel is built with it in the same way, and no release carries one yet.

A release's files are, for each `<arch>`, `amd64` and `arm64`:

| File | What |
|---|---|
| `relay_linux_<arch>` | The relay |
| `linux-vm_<arch>_kernel`, `linux-vm_<arch>_initramfs` | The appliance, as the shape `linux-vm/v1`: `vmlinuz` and `initramfs` |
| `linux-vm_<arch>_contents.json` | Its `manifest.json`, with the offer of its kernel's source |
| `oci-image_<arch>.tar` | The image, as the shape `oci-image/v1`: `docker save --platform linux/<arch>`'s file, which `docker load -i` takes |

for `amd64` alone:

| File | What |
|---|---|
| `hyperv-vm_amd64_disk.vhdx` | The appliance's Hyper-V variant, as the shape `hyperv-vm/v1`: `appliance.vhdx` |
| `hyperv-vm_amd64_contents.json` | Its `manifest.json`, with the offers of its kernel's and its stub's source |

and `relay-release.json`, which describes them all.

**Keep the source of the kernel and the stub.** The notes and the `contents`
files offer the source of the images' kernel, and of the Hyper-V disk's boot
stub, for three years from the release, and the offers must hold when a link in
them no longer does. Whoever pushes the tag keeps, for those three years, a copy
of what the notes link: the upstream files, checked against their sha256, and
Alpine's recipes, each the whole directory the notes link, at the tag or the
commit in the link. In an empty directory, with the release's tag:

```sh
gh release download <tag> -R buildwarden/buildwarden-relay -p hyperv-vm_amd64_contents.json
jq -r '.kernel.source_offer, .uki.stub.source_offer' hyperv-vm_amd64_contents.json > offers.txt
sed -n 's/^- \(https:.*\) (sha256 \(.*\))$/\2 \1/p' offers.txt |
  while read -r sum url; do curl -fLO "$url" && echo "$sum  ${url##*/}" | sha256sum --check; done
sed -n 's|^- https://github.com/alpinelinux/aports/tree/\([^/]*\)/\(.*\)$|\1 \2|p' offers.txt |
  while read -r rev recipe; do
    curl -fL -o aports.tar.gz "https://github.com/alpinelinux/aports/archive/$rev.tar.gz" &&
      tar -xzf aports.tar.gz "aports-${rev#v}/$recipe" && rm aports.tar.gz
  done
```

A request comes as an issue here; answer it with that copy.

**The package's access.** The publish job pushes with its own token, which
can write to `ghcr.io/buildwarden/relay` only once the package lets this
repository: in the package's settings, Manage Actions access, add
`buildwarden-relay` with the role Write. Without it the first push fails,
with the release still a draft; grant it and run the workflow again.

To try the workflow, label a pull request `release`: it runs everything but
the tag's checks and the publishing, and again at each push, which cancels
the run of the older head.

To release your own build of the relay, build it with a version of your own
and put each platform's binary in a directory under its name, one or both of
`relay_linux_amd64` and `relay_linux_arm64`:

```sh
export RELAY_VERSION=1.0.0+internal.1
cargo build --locked --release -p relay-native --target x86_64-unknown-linux-musl
mkdir release
cp target/x86_64-unknown-linux-musl/release/relay release/relay_linux_amd64
cargo xtask release manifest release
cargo xtask release check release
```

To release the appliance too, build it with the same `RELAY_VERSION`; its
build leaves the binary it holds at the same place. Put its three files beside
that binary before `manifest`:

```sh
cargo xtask appliance build
cp target/x86_64-unknown-linux-musl/release/relay release/relay_linux_amd64
cp target/appliance/x86_64/vmlinuz release/linux-vm_amd64_kernel
cp target/appliance/x86_64/initramfs release/linux-vm_amd64_initramfs
cp target/appliance/x86_64/manifest.json release/linux-vm_amd64_contents.json
cargo xtask release manifest release
sudo env "PATH=$PATH" target/debug/xtask release check release
```

To release the Hyper-V disk too, build the variant with the same
`RELAY_VERSION`, on Linux, and put its two files there as well, before
`manifest`:

```sh
cargo xtask appliance build -platform hyperv
cp target/appliance/x86_64-hyperv/appliance.vhdx release/hyperv-vm_amd64_disk.vhdx
cp target/appliance/x86_64-hyperv/manifest.json release/hyperv-vm_amd64_contents.json
```

To release the image too, build it from the same binary and save one
platform's image as its file, beside the binary, before `manifest`:

```sh
cp target/x86_64-unknown-linux-musl/release/relay target/conformance/relay
docker build --platform linux/amd64 -f image/Dockerfile -t my-relay:1 target/conformance
docker save --platform linux/amd64 my-relay:1 > release/oci-image_amd64.tar
cargo xtask release manifest release -image registry.example/team/relay
```

`-image` names the repository, `<registry>/<path>` with no tag and no digest,
that you push the images to: each entry then names its image there by the
digest of its manifest, which a push of the file with
`skopeo copy --preserve-digests oci-archive:release/oci-image_amd64.tar
docker://registry.example/team/relay@<that digest>` keeps. Without `-image`
the entry names no registry, and the file is the image.

`manifest` writes `release/relay-release.json` from the files, `RELAY_VERSION`
and the specifications pinned in `conformance/`. It refuses an image file
without the binary of its architecture, and one that is not an OCI image
layout of one image for its platform, such as a `docker save` of more than
one platform's. It refuses an image without its kernel, its initramfs or the
binary of its architecture, a Hyper-V `contents` file without its disk, and an
image or a disk whose `contents` names another relay than that binary, or
another build's files. A `contents` file may be left out: `check` still finds
the binary in the image, but not in the disk. `check` needs Go, and runs the
relay-release-forms, relay-shape-linux-vm, relay-shape-hyperv-vm and
relay-shape-oci-image suites on the directory, or on the https base location
of a published release. On Linux it starts the host's binary in the harness's
sandbox, which needs unprivileged user namespaces or root, and boots the image
for the host's architecture, which needs root and qemu (`sudo apt-get install
qemu-system-x86`, or `qemu-system-arm`), and starts the image file for it with
docker, as root. It reads the Hyper-V disk back to the file its firmware boots,
and boots it nowhere. A release with no image, no disk or no image file has
the cases of that shape's suite reported not applicable. The directory is then
a release: serve it over https, or point a launcher at it. If you give the
image to others, its kernel's licence, GPLv2, asks you to give them its source
or an offer of your own, and the disk's boot stub's, the LGPL, the same of the
stub's: the ones in `contents` are this project's, for its own releases.

## The unikernel

```sh
cargo xtask unikernel build
cargo xtask conformance build
sudo env "PATH=$PATH" target/debug/xtask conformance run -target relay-unikernel-x86_64 -target relay-unikernel-x86_64-frames
```

`unikernel build [-arch x86_64|aarch64]` (Linux and macOS, with network and
`git`) fetches the kernel's and the loader's forks at the commits `pins.toml`
names, builds each, links relay-hermit with the kernel, and writes
`target/unikernel/<arch>/{loader,relay}` (docs/running.md, "The unikernel").
Its conformance targets:

| Target | Host | Build link |
|---|---|---|
| `relay-unikernel-x86_64` | Linux, as root | a kernel interface |
| `relay-unikernel-x86_64-frames` | Linux, as root | a frame link to the harness's own stack |
| `relay-unikernel-aarch64` | macOS on Apple silicon, unprivileged, under HVF | the same |

As an appliance's, a unikernel target runs only when named, or, for
`relay-unikernel-x86_64`, with `-smoke`, and is refused when it is not built.
Under emulation the suites pass on `relay-unikernel-x86_64`, but the case that
sends more than 256 MiB of output (GUEST-38) needs a minute or more of its
two there, and on `relay-unikernel-x86_64-frames` can run out of them.

What a change to relay-hermit must keep in mind: Hermit runs on one CPU, and
some of its socket calls block their thread though the socket is
non-blocking (closing a connection, receiving from an empty UDP socket). One
thread, a reactor on mio, waits for every socket's events; the blocking
calls are made on threads of their own, or only after an event; and every
deadline is tokio's (`crates/relay-hermit/src/net.rs` says how). It needs the
kernel fork at `v0.13.2-bw.3` or later: before it, connecting blocks too, and
the fork's `CARRIED.md` says what else failed.

## The throughput table

```sh
cargo xtask bench build
sudo env "PATH=$PATH" target/debug/xtask bench run
```

On Linux on x86_64 with `/dev/kvm`. It times one workload through every form
of the relay, and prints a table that it also writes to `target/bench/`;
[`bench/README.md`](bench/README.md) says what is timed and what may be
compared. No number passes or fails anything, and CI does not run it.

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

Relay code uses no `unsafe` but at two named sites, no filesystem, no spawned process, no build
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
