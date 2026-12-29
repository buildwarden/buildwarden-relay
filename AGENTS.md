# AGENTS.md

Context for AI agents working in this repository. It is a map, not a
rulebook: each rule lives in one of the places it points to.

This is the BuildWarden relay (`buildwarden/buildwarden-relay`), the Rust
rewrite of the relay: the build environment's only network path, which records
every byte the build receives to a signed ledger and streams every output to
the host's collector. It is a component of the componentization program. It is
one crate, whose binary `relay` serves on Linux only, over the kernel's
network path. The appliance is a Linux VM image whose one service is `relay`.

## Where things are

| You need | Read |
|---|---|
| The relay's invariants (no `unsafe`, no filesystem, no process, no build script, admitted dependencies), what the appliance's init may do, and the check that enforces each | [`docs/invariants.md`](docs/invariants.md) |
| How the relay is launched and what a user sees: refusals, exit statuses, log, ports, replies; the appliance's boot keys, NICs, firewall and console | [`docs/running.md`](docs/running.md) |
| The gate, run before every push and by the loop and CI | `cargo xtask gate` ([`xtask/`](xtask/)); [`CONTRIBUTING.md`](CONTRIBUTING.md) for setup |
| The toolchain, the tool versions, the Go relay's commit and the appliance's Alpine release | [`pins.toml`](pins.toml), held by `cargo xtask check-pins` |
| The appliance: its init, its firewall in nft's words, the kernel modules it loads, the offers of the source of its kernel and of its Hyper-V variant's boot stub | [`appliance/`](appliance/); `cargo xtask appliance` |
| The relay | [`crates/relay`](crates/relay): one crate, the library and the binary `relay`; its sockets are in `src/unix` alone |
| The relay's rules, RELAY-, and the check that holds each | [`docs/rules.md`](docs/rules.md) |
| The ledger format the relay writes, its metadata schemas and their rule, RELAY-05 | [`build-ledger/README.md`](https://github.com/buildwarden/buildwarden-specs/blob/program/componentization/build-ledger/README.md) of `buildwarden/buildwarden-specs`, at the versions [`conformance/ledger/go.mod`](conformance/ledger/go.mod) pins |
| The GLOBAL- rules, until M6 moves them here | [`buildwarden/buildwarden`](https://github.com/buildwarden/buildwarden), `docs/development/global.md` |
| The seam specifications the relay is held to, and the conformance hook | [`buildwarden/buildwarden-specs`](https://github.com/buildwarden/buildwarden-specs); [`conformance/README.md`](conformance/README.md) |
| How a release is made: the tag, `release.yml`, `cargo xtask release` | [`CONTRIBUTING.md`](CONTRIBUTING.md), "Releasing" |
| The differential run against the Go relay, and the schema check of every record's metadata | [`parity/README.md`](parity/README.md); `cargo xtask parity` |
| The throughput of the relay's forms, side by side | [`bench/README.md`](bench/README.md); `cargo xtask bench` |
| The program: where it ends, the seams, the milestones (Track R, M1 to M6) | `docs/program/componentization.md` in [`buildwarden/buildwarden-ai-workflow`](https://github.com/buildwarden/buildwarden-ai-workflow) |
| How work is designed, queued, reviewed and merged | `LOOP.md` in [`buildwarden/buildwarden-ai-workflow`](https://github.com/buildwarden/buildwarden-ai-workflow); this repository's profile is [`loop-profile.yaml`](loop-profile.yaml) |
| The VZ spike (M0), cited by path from the program and the forks | [`spike/`](spike/), outside the workspace; a record, not changed |

## Working here

- `program/componentization` is the program trunk. It moves only by merged
  pull requests: no agent pushes to it, force-pushes it or deletes it, and
  the same holds for `main`.
- Before pushing: `cargo xtask gate`. It stops at the first failure and names
  the step; a tool it lacks is a failure that names the install command.
- A change to what enforces an invariant (`crates/`, `xtask/`, the manifests
  and lock file, `pins.toml`, `clippy.toml`, `deny.toml`, `.cargo/`,
  `.github/`, `SECURITY.md`, `loop-profile.yaml`, `appliance/`) raises the loop's security
  trigger. There is no suppression mechanism: an exception is a design
  change.
