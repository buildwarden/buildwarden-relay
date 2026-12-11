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

- **Go**, only for the conformance hook (`cargo xtask conformance`) and the
  parity run (`cargo xtask parity`), at the version the `go` line of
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
conformance hook and the parity run.

## Running the conformance suites

```sh
cargo xtask conformance build
sudo env "PATH=$PATH" target/debug/xtask conformance run
```

`build`, as yourself, builds the relay as a static binary for the host's musl
triple, stages it at `target/conformance/relay`, checks that it refuses each
malformed launch (FORM-29) with exit status 2 before it listens, builds the image
`buildwarden-relay:conformance` (`image/Dockerfile`), and builds each pinned
suite. `run` needs root: the harness makes network namespaces, binds the low
ports and gives vm mode `CAP_NET_ADMIN`. It runs every suite against each
target in `conformance/targets/`, with no cargo, rustup or Go build in it.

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
