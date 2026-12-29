# The conformance hook

The seam specifications of
[buildwarden/buildwarden-specs](https://github.com/buildwarden/buildwarden-specs)
each ship a black-box conformance suite. This directory pins the five suites
that run against a relay, the same five buildwarden runs against its Go relay,
and the four that check a relay's release:

| Directory | Specification | Pinned at |
|---|---|---|
| `relay-claim/` | the relay's claim | `v0.2.0-dev.6` |
| `relay-guest-api/` | the relay guest API | `v0.2.0-dev.5` |
| `collector-outputs/` | the collector protocol, outputs | `v0.2.0-dev.6` |
| `collector-inputs/` | the collector protocol, inputs | `v0.2.0-dev.5` |
| `bootstrap-config/` | the bootstrap configuration | `v0.2.0-dev.5` |
| `relay-release-forms/` | the relay's release forms | `v0.1.0-dev.6` |
| `relay-shape-linux-vm/` | the shape `linux-vm/v1` of a release, the appliance | `v0.1.0-dev.3` |
| `relay-shape-hyperv-vm/` | the shape `hyperv-vm/v1` of a release, the appliance's Hyper-V variant | `v0.1.0-dev.1` |
| `relay-shape-oci-image/` | the shape `oci-image/v1` of a release, the image | `v0.1.0-dev.1` |

The ledger format the relay writes has no suite. Its ten directories are pinned
together, in `ledger/go.mod` (**The ledger format's pins**, below).

Each other `<directory>/go.mod` requires one specification at a release and names
its command, `bw-conformance-<directory>`, in a `tool` directive. It carries
no `replace` line and never names a commit: `cargo xtask conformance` fails
on either, with one exception, below.

The five of a relay require the harness, buildwarden-specs' `conformance`, at
`v0.3.0-dev.8`, and so do `parity/driver` and `bench`: `cargo xtask
check-pins` holds those two to the harness that the five of a relay require.
The four of a release require it at `v0.3.0-dev.8`, but
`relay-shape-oci-image/` at `v0.3.0-dev.9`: they may each require another
version, since they run on a release's files and beside no other.

**While no tag is made for an item's specifications** (Jeff's relaxed
pinning, 2026-12-11), its pins may name the head commit of the
specifications' pull request instead, so that the new suites run in this
repository's CI while the item is built and reviewed. The item lists the
commit in `INTERIM` in
[`xtask/src/conformance.rs`](../xtask/src/conformance.rs), which is empty
otherwise. Every module that needs an untagged version then names that one
commit: its specification is required at its pseudo-version, and the harness
version the specification's `go.mod` requires, when it has no tag yet either,
is mapped by one `replace` line to the same harness at the same commit:

```
require github.com/buildwarden/buildwarden-specs/relay-claim <pseudo-version of the commit>

replace github.com/buildwarden/buildwarden-specs/conformance <version> => github.com/buildwarden/buildwarden-specs/conformance <pseudo-version of the commit>
```

`cargo xtask conformance` accepts no other `replace` line, no commit that is
not listed, and no two commits in one module. Once the specifications' pull
request has merged and its tags are pushed, the item's last commit here moves
the pins to the tags, as below, which drops the `replace` lines, and takes
the commit out of `INTERIM`.

A release of the relay names these pins as the specifications it implements,
so a release's tag is refused while any is at a commit (CONTRIBUTING.md,
"Releasing").

`cargo xtask conformance` builds each command from its own module with
`GOWORK=off`, so each carries the harness its own release names, then runs
every suite but the four of a release, which `cargo xtask release check` runs on
its files, against each target file in [`targets/`](targets/) whose `os`
names this host's and that needs no image; a target of the appliance (by
kernel links on Linux, under qemu or firecracker, by frame links on macOS,
under qemu or Apple's Virtualization framework) runs only when named (`run -target <name>`) or through `run -smoke`
([`targets/README.md`](targets/README.md)). With no target file it says so and passes: the relay has
no behaviour to run a suite against until M2 adds a target. It needs Go, at
the version the modules' `go` line names, and is not part of `cargo xtask
gate`; CI's `conformance` job runs it. On a Mac `build` also needs `swiftc` and
`codesign`: it compiles and signs the harness's `vzrun`, which starts a VM for
the framework, from the harness module the pins resolve to, to
`target/conformance/bin/vzrun`. On Linux on x86_64 `build` also fetches the
pinned firecracker (`pins.toml` `[firecracker]`), checks its archive's sha256
before it opens it, and writes its one program to
`target/conformance/bin/firecracker`, for the firecracker target; it needs
the network the first time. On Linux on aarch64 it fetches none and says so.

## The ledger format's pins

`ledger/go.mod` pins the specification of the ledger format, in
buildwarden-specs: `build-ledger`, the wire format, and one directory for each
of its nine schemas, listed in that directory's
[`README.md`](https://github.com/buildwarden/buildwarden-specs/blob/program/componentization/build-ledger/README.md). Each is
versioned by itself, so the file holds ten versions, each kept there by a `tool`
line. No suite is built from it. The parity run takes the metadata schemas from
it ([`parity/README.md`](../parity/README.md)), and a release's manifest names
each of the ten among the specifications the relay implements.

One command moves them together. It reads the ten names from the file itself:

```sh
cd conformance/ledger && export GOWORK=off
go get $(go list tool | sed 's/$/@<commit or version>/') && go mod tidy
```

To move some of them alone, give `go get` those: `go get
github.com/buildwarden/buildwarden-specs/metadata-artifact@v0.2.0`. `cargo xtask
check-pins` refuses the file when it lacks one of the ten, when it names two
commits, and when it names a commit that `INTERIM` does not list.

## Moving a pin

A suite's module is written from nothing at a release, then tidied, with
`GOWORK=off`. For `relay-claim` at `v0.2.0`, `conformance/relay-claim/go.mod`
becomes:

```
module github.com/buildwarden/buildwarden-relay/conformance/relay-claim

go <the go line of the specification's own go.mod at v0.2.0>

tool github.com/buildwarden/buildwarden-specs/relay-claim/cmd/bw-conformance-relay-claim

require github.com/buildwarden/buildwarden-specs/relay-claim v0.2.0
```

and then, in that directory, `GOWORK=off go mod tidy`. Writing it from
nothing, rather than `go get` in place, drops the harness version the old
pin brought.

Moving a pin changes what the relay is held to at a seam, so it is a design
decision, not a dependency bump.
