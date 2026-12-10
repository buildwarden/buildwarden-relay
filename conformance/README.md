# The conformance hook

The seam specifications of
[buildwarden/buildwarden-specs](https://github.com/buildwarden/buildwarden-specs)
each ship a black-box conformance suite. This directory pins the five suites
that run against a relay, the same five buildwarden runs against its Go relay:

| Directory | Specification | Pinned at |
|---|---|---|
| `relay-claim/` | the relay's claim | `v0.1.0` |
| `relay-guest-api/` | the relay guest API | `v0.1.0` |
| `collector-outputs/` | the collector protocol, outputs | `v0.2.0-dev.1` |
| `collector-inputs/` | the collector protocol, inputs | `v0.1.0` |
| `bootstrap-config/` | the bootstrap configuration | `v0.1.0` |

Each `<directory>/go.mod` requires one specification at a release and names
its command, `bw-conformance-<directory>`, in a `tool` directive. It carries
no `replace` line and never names a commit: `cargo xtask conformance` fails
on either.

`cargo xtask conformance` builds each command from its own module with
`GOWORK=off`, so each carries the harness its own release names, then runs
every suite against each target file in [`targets/`](targets/) whose `os`
names this host's. With no target file it says so and passes: the relay has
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
