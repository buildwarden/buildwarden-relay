# The relay's invariants

What the relay's code may never do, and the check that enforces each. Every
check runs in `cargo xtask gate`, which the loop's fast gate and CI's `gate`
job run; each one is itself tested by a lint fixture that must fail with that
check's lint (`cargo xtask lint-fixtures`), unless its section names it as
having none. There is no suppression mechanism: no `allow`, no exemption
list, and the gate fails on each way of making one ("No suppression"). An
exception is a change to the relay's design, and every file below raises the
loop's security trigger when it changes.

"Relay code" is every crate under `crates/`. `xtask/` is contributor tooling
that runs on the host and is held to the lints but not to the filesystem and
process bans; `lint-fixtures/` holds the cases and compiles to nothing. No
other member, and no path dependency that is not a member, may exist
(`cargo xtask check-pins`), so no code the relay links escapes the checks.

Clippy sees the cfg branches the gate compiles: the host's, and on the Hermit
channel those of `x86_64-unknown-hermit` and `aarch64-unknown-hermit`. The
source scan reads every cfg branch and macro input, but only for what it
scans for: the paths, the keyword and the attributes its rows below name.
What clippy alone bans (`Path`'s filesystem methods, `std::env`'s, the
panicking calls) is checked in the branches the gate compiles; in a branch
for another system (`cfg(windows)`, `cfg(target_os = "macos")`) it is not.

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
| `std::fs`'s types and free functions, the filesystem methods of `std::path::Path`, `std::env::{temp_dir, set_current_dir}`: `disallowed_types` and `disallowed_methods`, denied, on the host and for both Hermit targets | `clippy.toml`; `cargo xtask gate`'s clippy and hermit steps |
| A path or `use` of `std::fs`, `std::os::*::fs`, `tokio::fs`, `async_std::fs` or `smol::fs`, in every cfg branch and macro input | `cargo xtask lint-sources` |
| tokio's `fs` and `full` features | `deny.toml`, `[[bans.features]]` |

Fixtures: `fs-read`, `fs-file`, `path-exists`, `env-temp-dir` (clippy);
`hermit-path-exists` (clippy on the Hermit channel, for each Hermit target);
`sources/tokio_fs.rs`, `sources/cfg_branch.rs`, `sources/os_fs.rs`,
`sources/in_macro.rs`; `deny/tokio-feature` (`feature-banned`).

## No spawned process

| Check | Where |
|---|---|
| `std::process::{Command, Child, Stdio}` and `Command::new`, denied, on the host and for both Hermit targets | `clippy.toml`; `cargo xtask gate`'s clippy and hermit steps |
| A path or `use` of those, of `std::os::*::process`, `tokio::process`, `async_process` or `smol::process`, a glob that brings one in, or a name bound to a module that holds one | `cargo xtask lint-sources` |
| tokio's `process` and `full` features | `deny.toml`, `[[bans.features]]` |

`std::process::{exit, abort, id}` are allowed: they spawn nothing.

Fixtures: `process-command` (clippy); `sources/process_alias.rs`,
`sources/process_glob.rs`; `deny/tokio-feature` (`feature-banned`).

## Errors are returned, not panicked (GLOBAL-03)

| Check | Where |
|---|---|
| `unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented` and `dbg_macro` denied; the panicking ones allowed in tests | `Cargo.toml`, `[workspace.lints.clippy]`; `clippy.toml` |
| Clippy's `all` and `pedantic` groups, run with `-D warnings`, on the host and for both Hermit targets | the same; `cargo xtask gate`'s clippy and hermit steps |

A pedantic lint that proves noise is turned off by name, in a pull request that
says why.

Fixtures: `unwrap`, `expect`, `panic`, `todo`, `unimplemented`, `dbg`;
`hermit-unwrap` (clippy on the Hermit channel, for each Hermit target).

## No suppression

Every lint above holds wherever it is set, and nothing in the repository may
lower one for some code.

| Check | Where |
|---|---|
| An `allow` or `expect` attribute, also inside `cfg_attr`, that names a clippy lint, `unsafe_code` or `warnings`, and `clippy::msrv`, which moves the bound `incompatible_msrv` checks, in relay code, in every cfg branch and macro input | `cargo xtask lint-sources` |
| No `clippy.toml` but the root's and xtask's, and no `.clippy.toml`, in any member's directory or above it: clippy reads the nearest, which would replace the root's bans | `cargo xtask check-pins` |
| `.cargo/config.toml` sets no `rustflags` (a `-A` there allows a lint) and no `CLIPPY_` variable under `[env]` (`CLIPPY_CONF_DIR` points clippy at another configuration) | the same |

Fixtures: `sources/lint_allow.rs`, `sources/lint_expect_cfg_attr.rs`,
`sources/clippy_msrv.rs`; `pins/clippy-toml`, `pins/cargo-config`.

## Nothing newer than Hermit can compile

The unikernel builds on the nightly the carried `hermit-rs` pins, so
relay-core must build with it as well as with the host's stable.

| Check | Where |
|---|---|
| `rust-version = "1.94"`, the Hermit channel's last stable release, and `incompatible_msrv` denied: a std API stabilized later fails | `Cargo.toml` |
| No feature gate (`#![feature]`, also inside `cfg_attr`) in relay-core | `cargo xtask lint-sources` |
| On the Hermit channel, with `-Zbuild-std`, for `x86_64-unknown-hermit` and `aarch64-unknown-hermit`: relay-core built, then clippy with `-D warnings` on relay-core and relay-hermit; relay-core's tests run on that channel on the host: syntax stabilized later fails | `cargo xtask gate`'s hermit step |

`rust-version` moves only when `pins.toml`'s Hermit channel moves.

Fixtures: `api-after-msrv` (clippy, `incompatible_msrv`); `syntax-after-msrv`
(the Hermit channel, E0658); `sources/feature_gate.rs`.

## Dependencies are locked and admitted

| Check | Where |
|---|---|
| `Cargo.lock` committed, and every cargo command passes `--locked` | `cargo xtask check-pins` (the lock file exists); `xtask/`, `.cargo/config.toml`, `.github/workflows/ci.yml` (no fixture: it is how the commands are written) |
| Advisories, yanked versions included | `deny.toml`, `[advisories]` (no fixture: what they flag is the advisory database of the day) |
| Licences: Apache-2.0, MIT, BSD-2-Clause, BSD-3-Clause, ISC, 0BSD, Zlib, Unicode-3.0 | `deny.toml`, `[licenses]` |
| Pure Rust: `openssl`, `openssl-sys`, `native-tls`, `cmake`, `bindgen`, `pkg-config` and `cc` banned; one version of each crate; no wildcard version but a path dependency of an unpublished crate | `deny.toml`, `[bans]` |
| crates.io only; no git source | `deny.toml`, `[sources]` |

The graph cargo-deny checks covers every target a relay form is built for: the
two musl Linux targets, both Hermit targets, `aarch64-apple-darwin` and
`x86_64-pc-windows-msvc`; and every feature, so nothing banned waits behind
one that a later build turns on.

Fixtures: `deny/banned` and `deny/banned-feature` (`banned`), `deny/duplicate`
(`duplicate`), `deny/wildcard` (`wildcard`), `deny/git-source`
(`source-not-allowed`), `deny/licence` (`rejected`).

## Toolchains and forks are pinned in one place

| Check | Where |
|---|---|
| `rust-toolchain.toml` names `pins.toml`'s host channel | `cargo xtask check-pins` |
| A workflow names no toolchain, and installs no tool, at a version `pins.toml` does not give | the same |
| Every member sits under `crates/` (or is `xtask` or `lint-fixtures`) and has `[lints] workspace = true` and `publish.workspace = true`; every path package in `Cargo.lock` is such a member | the same |
| Each fork's tag still names its commit, and `hermit-rs` at that commit still pins the Hermit channel | `cargo xtask check-pins --online`, weekly and on demand in CI |

Fixtures: `pins/toolchain-mismatch`, `pins/member-lints`, `pins/member-publish`,
`pins/member-outside-crates`, `pins/implicit-member`.
