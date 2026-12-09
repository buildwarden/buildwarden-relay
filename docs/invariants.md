# The relay's invariants

What the relay's code may never do, and the check that enforces each. Every
check runs in `cargo xtask gate`, which the loop's fast gate and CI's `gate`
job run; each one is itself tested by a lint fixture that must fail with that
check's lint (`cargo xtask lint-fixtures`). There is no suppression mechanism:
no `allow`, no exemption list. An exception is a change to the relay's design,
and every file below raises the loop's security trigger when it changes.

"Relay code" is every crate under `crates/`. `xtask/` is contributor tooling
that runs on the host and is held to the lints but not to the filesystem and
process bans; `lint-fixtures/` holds the cases and compiles to nothing.

## No `unsafe`

| Check | Where |
|---|---|
| `unsafe_code = "forbid"` for every member | `Cargo.toml`, `[workspace.lints.rust]` |
| `#![forbid(unsafe_code)]` at each relay crate's root | `crates/*/src/{lib,main}.rs` |
| The keyword `unsafe` anywhere in relay code, in every cfg branch and macro input | `cargo xtask lint-sources` |

Fixtures: `unsafe-code` (clippy, `unsafe_code`); `sources/unsafe_keyword.rs`.

## No filesystem (RELAY-07)

The relay keeps no build state on disk: every input it serves and every output
it makes goes through the collector (buildwarden's `docs/development/relay.md`,
RELAY-07).

| Check | Where |
|---|---|
| `std::fs`'s types and free functions, the filesystem methods of `std::path::Path`, `std::env::{temp_dir, set_current_dir}`: `disallowed_types` and `disallowed_methods`, denied | `clippy.toml` |
| A path or `use` of `std::fs`, `std::os::*::fs`, `tokio::fs`, `async_std::fs` or `smol::fs`, in every cfg branch and macro input | `cargo xtask lint-sources` |
| tokio's `fs` and `full` features | `deny.toml`, `[[bans.features]]` |

Fixtures: `fs-read`, `fs-file`, `path-exists`, `env-temp-dir` (clippy);
`sources/tokio_fs.rs`, `sources/cfg_branch.rs`, `sources/os_fs.rs`,
`sources/in_macro.rs`.

## No spawned process

| Check | Where |
|---|---|
| `std::process::{Command, Child, Stdio}` and `Command::new`, denied | `clippy.toml` |
| A path or `use` of those, of `std::os::*::process`, `tokio::process`, `async_process` or `smol::process`, a glob that brings one in, or a name bound to a module that holds one | `cargo xtask lint-sources` |
| tokio's `process` and `full` features | `deny.toml`, `[[bans.features]]` |

`std::process::{exit, abort, id}` are allowed: they spawn nothing.

Fixtures: `process-command` (clippy); `sources/process_alias.rs`,
`sources/process_glob.rs`.

## Errors are returned, not panicked (GLOBAL-03)

| Check | Where |
|---|---|
| `unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented` and `dbg_macro` denied; the panicking ones allowed in tests | `Cargo.toml`, `[workspace.lints.clippy]`; `clippy.toml` |
| Clippy's `all` and `pedantic` groups, run with `-D warnings` | the same; `cargo xtask gate`'s clippy step |

A pedantic lint that proves noise is turned off by name, in a pull request that
says why.

Fixtures: `unwrap`, `expect`, `panic`, `todo`, `unimplemented`, `dbg`.

## Nothing newer than Hermit can compile

The unikernel builds on the nightly the carried `hermit-rs` pins, so
relay-core must build with it as well as with the host's stable.

| Check | Where |
|---|---|
| `rust-version = "1.94"`, the Hermit channel's last stable release, and `incompatible_msrv` denied: a std API stabilized later fails | `Cargo.toml` |
| No feature gate (`#![feature]`, also inside `cfg_attr`) in relay-core | `cargo xtask lint-sources` |
| relay-core built and relay-hermit checked for `x86_64-unknown-hermit` and `aarch64-unknown-hermit` on the Hermit channel, with `-Zbuild-std`; relay-core's tests run on that channel on the host: syntax stabilized later fails | `cargo xtask gate`'s hermit step |

`rust-version` moves only when `pins.toml`'s Hermit channel moves.

Fixtures: `api-after-msrv` (clippy, `incompatible_msrv`); `syntax-after-msrv`
(the Hermit channel, E0658); `sources/feature_gate.rs`.

## Dependencies are locked and admitted

| Check | Where |
|---|---|
| `Cargo.lock` committed, and every cargo command passes `--locked` | `xtask/`, `.cargo/config.toml`, `.github/workflows/ci.yml` |
| Advisories, yanked versions included | `deny.toml`, `[advisories]` |
| Licences: Apache-2.0, MIT, BSD-2-Clause, BSD-3-Clause, ISC, 0BSD, Zlib, Unicode-3.0 | `deny.toml`, `[licenses]` |
| Pure Rust: `openssl`, `openssl-sys`, `native-tls`, `cmake`, `bindgen`, `pkg-config` and `cc` banned; one version of each crate; no wildcard version but a path dependency of an unpublished crate | `deny.toml`, `[bans]` |
| crates.io only; no git source | `deny.toml`, `[sources]` |

The graph cargo-deny checks covers every target a relay form is built for: the
two musl Linux targets, both Hermit targets, `aarch64-apple-darwin` and
`x86_64-pc-windows-msvc`.

Fixtures: `deny/banned` (`banned`), `deny/git-source` (`source-not-allowed`),
`deny/licence` (`rejected`).

## Toolchains and forks are pinned in one place

| Check | Where |
|---|---|
| `rust-toolchain.toml` names `pins.toml`'s host channel | `cargo xtask check-pins` |
| A workflow names no toolchain, and installs no tool, at a version `pins.toml` does not give | the same |
| Every member has `[lints] workspace = true` and `publish.workspace = true` | the same |
| Each fork's tag still names its commit, and `hermit-rs` at that commit still pins the Hermit channel | `cargo xtask check-pins --online`, weekly and on demand in CI |

Fixture: `pins/toolchain-mismatch`.
