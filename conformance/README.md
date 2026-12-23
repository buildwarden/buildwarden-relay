# The conformance hook

The seam specifications of
[buildwarden/buildwarden-specs](https://github.com/buildwarden/buildwarden-specs)
each ship a black-box conformance suite. This directory pins the five suites
that run against a relay, the same five buildwarden runs against its Go relay,
and the one that checks a relay's release:

| Directory | Specification | Pinned at |
|---|---|---|
| `relay-claim/` | the relay's claim | buildwarden-specs `6bffa3e`, for `v0.2.0-dev.2` |
| `relay-guest-api/` | the relay guest API | buildwarden-specs `6bffa3e`, with GUEST-57 to GUEST-60 |
| `collector-outputs/` | the collector protocol, outputs | buildwarden-specs `6bffa3e`, for `v0.2.0-dev.2` |
| `collector-inputs/` | the collector protocol, inputs | buildwarden-specs `6bffa3e`, for `v0.2.0-dev.1` |
| `bootstrap-config/` | the bootstrap configuration | buildwarden-specs `6bffa3e`, for `v0.2.0-dev.1` |
| `relay-release-forms/` | the relay's release forms | buildwarden-specs `6bffa3e`, for `v0.1.0-dev.2` |

Each `<directory>/go.mod` requires one specification at a release and names
its command, `bw-conformance-<directory>`, in a `tool` directive. It carries
no `replace` line and never names a commit: `cargo xtask conformance` fails
on either, with one exception, below.

**While no tag is made for an item's specifications** (Jeff's relaxed
pinning, 2026-12-11), its pins name the head commit of the specifications'
pull request instead: `3619a2c`, buildwarden-specs#18
(`relay-control-plane-build-link`), whose pins stay at its head commit once it
merges, with no tag; `b5e12a1`, buildwarden-specs#20
(`m5-truststore-endpoints`), until its tags are made; `a97e5c2`,
buildwarden-specs#19 (`m3-relay-host-mode`, the harness's darwin start for a
frames-link relay, at its head after its merge of #20), until its tags are
made; and now `6bffa3e`, of `m3-relay-unikernel` (the harness's `qemu`
launcher with a frame link and on darwin), until its tags are made. Every module names the same commit, since each requires the one harness `parity/driver`
and `bench` require (`check-pins`). So the new suites run in this repository's CI while the
item is built and reviewed. Each specification is then required at the
pseudo-version of that commit, and the harness version the specification's
`go.mod` requires, which has no tag yet either, is mapped by one `replace`
line to the same harness at the pseudo-version of the same commit:

```
require github.com/buildwarden/buildwarden-specs/relay-claim v0.2.0-dev.1.0.20261222204443-6bffa3e02f69

replace github.com/buildwarden/buildwarden-specs/conformance v0.3.0-dev.3 => github.com/buildwarden/buildwarden-specs/conformance v0.3.0-dev.2.0.20261222204443-6bffa3e02f69
```

`cargo xtask conformance` accepts a specifications module at a pseudo-version
and such a `replace` line (a module of the specifications at a version, to
the same module at a pseudo-version) when every pseudo-version in the module
names the same one of those commits (`INTERIM` in
[`xtask/src/conformance.rs`](../xtask/src/conformance.rs)), and refuses every
other `replace` line. Once the specifications' pull request has merged and
its tags are pushed, the item's last commit here moves the pins to the tags,
as below, and drops the `replace` lines.

A release of the relay names these pins as the specifications it implements,
so a release's tag is refused while any is at a commit (CONTRIBUTING.md,
"Releasing").

`cargo xtask conformance` builds each command from its own module with
`GOWORK=off`, so each carries the harness its own release names, then runs
every suite but relay-release-forms, which `cargo xtask release check` runs on
a release's files, against each target file in [`targets/`](targets/) whose `os`
names this host's and that needs no image; a target of the appliance or the
unikernel runs only when named (`run -target <name>`) or through `run -smoke`
([`targets/README.md`](targets/README.md)). With no target file it says so and passes: the relay has
no behaviour to run a suite against until M2 adds a target. It needs Go, at
the version the modules' `go` line names, and is not part of `cargo xtask
gate`; CI's `conformance` job runs it.

## Moving a pin

A module is written from nothing at a release, then tidied, with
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
