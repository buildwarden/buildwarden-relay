# The relay's invariants

What the relay's code may never do, and the check that enforces each. Every
check runs in `cargo xtask gate`, which the loop's fast gate and CI's `gate`
job run. A check is tested
by a lint fixture that must fail with that check's lint (`cargo xtask
lint-fixtures`) where its section names one; where it says "no fixture", it
is not. There is no exemption list and no sanctioned `allow` but at the one
site "No `unsafe`" names: "No suppression" says which ways of lowering a
lint the gate fails on, and those it does not. An exception is a change to
the relay's design, and every file below raises the loop's security trigger
when it changes.

"Relay code" is every crate under `crates/`. `xtask/` is contributor tooling
that runs on the host and is held to the lints but not to the filesystem and
process bans; `lint-fixtures/` holds the cases and compiles to nothing;
`appliance/init`, the appliance's init, is held as "The appliance's init"
says. No other member, and no path dependency that is not a member, may
exist, and no relay crate may depend on one of the three (`cargo xtask
check-pins`), so no code the relay links escapes the checks.

Clippy sees the cfg branches the gate compiles: the host's target
(`x86_64-unknown-linux-gnu` in CI), in the dev profile, with each crate's
default features. The source scan reads every cfg branch and macro
input, but only for what it scans for: the paths, the keyword and the
attributes its rows below name. What clippy alone bans (`Path`'s filesystem
methods, `std::env`'s, the panicking calls) is checked in the branches the
gate compiles, and not in code under a cfg it does not set: another system
(`cfg(windows)`, `cfg(target_os = "macos")`), another target environment
(`cfg(target_env = "musl")`), `cfg(not(debug_assertions))`, or a feature that
is not a default. The one cfg that clippy's build alone sets, `clippy`, may
not be named: code under `cfg(not(clippy))` is compiled into every other
build and never seen by clippy ("No suppression").

## No `unsafe`

The relay's code has one `unsafe` block, in relay-native, and no
other is allowed. The rule behind it (Jeff, m3-relay-host-mode q3): `unsafe` is
acceptable where the relay's own code guards what the compiler cannot
check, and the guarded line is a notable simplification over the safe
alternative, since lower complexity is easier to maintain. Each such site is
named here, justified in a comment at the site, and allowed individually by
the checks below; anything else is a change to the relay's design.

relay-native's site: host mode adopts the frame socket `--fd` names with
`OwnedFd::from_raw_fd`, in `adopt` in
`crates/relay-native/src/unix/frames.rs`. What is at stake is I/O safety
alone: that the descriptor is open and that nothing else in the process owns
it. The launcher's contract (FORM-35: the descriptor is the build link's
frame socket, handed to the relay to own) and the call's position guarantee
both: it runs once, after the arguments are read and `getsockname` has
answered for the descriptor, before any thread starts or the relay opens a
descriptor. The socket is then tokio's safe `UnixDatagram`, with full async
I/O, and its family and type are checked (`AF_UNIX`, `SOCK_DGRAM`) before
anything is served. The safe alternative, a reader thread on nix's raw-fd
`recv` and `send`, carries the same hazard unlabelled and cannot read the
socket's type.

| Check | Where |
|---|---|
| `unsafe_code = "forbid"` for every member but relay-native; that one at `deny`, so that its one site can allow it | `Cargo.toml`, `[workspace.lints.rust]`; relay-core's and relay-native's `[lints.rust]`; `cargo xtask check-pins` fails when the workspace's or relay-core's is anything but `forbid`, or when relay-native's table is anything but the workspace's with `unsafe_code` at `deny` |
| `#![forbid(unsafe_code)]` at each relay crate's root, `#![deny(unsafe_code)]` at relay-native's (no fixture, and nothing checks it stays: the row above holds without it) | `crates/*/src/{lib,main}.rs` |
| The keyword `unsafe` anywhere in relay code, in every cfg branch and macro input, but the site's block, held to its exact tokens in its own file (`crates/relay-native/src/unix/frames.rs`), with one `allow(unsafe_code)` over it: a second of either there, or either anywhere else, is reported | `cargo xtask lint-sources` |

Fixtures: `unsafe-code` (clippy, `unsafe_code`); `sources/unsafe_keyword.rs`;
`sources/unsafe-beside-adoption` (a second `unsafe` beside the adoption, in
its own file); `pins/workspace-lints` (`unsafe_code` at `deny` in the
workspace's table and in relay-core's); `pins/native-lints` (relay-native's table with
`unsafe_code` at `allow`).

## No filesystem (RELAY-07)

The relay keeps no build state on disk: every input it serves and every output
it makes goes through the collector (buildwarden's `docs/development/relay.md`,
RELAY-07).

| Check | Where |
|---|---|
| `std::fs`'s types and free functions, the filesystem methods of `std::path::Path`, `std::env::{temp_dir, set_current_dir}`: `disallowed_types` and `disallowed_methods`, denied (forbidden in relay-core) | `clippy.toml`; `cargo xtask gate`'s clippy step |
| A path or `use` of `std::fs`, `std::os::*::fs`, `tokio::fs`, `async_std::fs` or `smol::fs`, in every cfg branch and macro input | `cargo xtask lint-sources` |
| tokio's `fs` and `full` features | `deny.toml`, `[[bans.features]]` |

Fixtures: `fs-read`, `fs-file`, `path-exists`, `env-temp-dir` (clippy);
`sources/tokio_fs.rs`, `sources/cfg_branch.rs`, `sources/os_fs.rs`,
`sources/in_macro.rs`; `deny/tokio-feature` (`feature-banned`).

## No spawned process

| Check | Where |
|---|---|
| `std::process::{Command, Child, Stdio}` and `Command::new`, denied (forbidden in relay-core) | `clippy.toml`; `cargo xtask gate`'s clippy step |
| A path or `use` of those, of `std::os::*::process`, `tokio::process`, `async_process` or `smol::process`, a glob that brings one in, or a name bound to a module that holds one | `cargo xtask lint-sources` |
| tokio's `process` and `full` features | `deny.toml`, `[[bans.features]]` |

`std::process::{exit, abort, id}` are allowed: they spawn nothing.

Fixtures: `process-command` (clippy); `sources/process_alias.rs`,
`sources/process_glob.rs`; `deny/tokio-feature` (`feature-banned`).

## No socket in relay-core

relay-core opens no socket: it works over the stream, listener, dialer and
datagram traits of its `io` module, which an entry point gives it over the
kernel's sockets on the host and over the relay's own stack on frames
(design, Decision 9). The other crates may.

| Check | Where |
|---|---|
| A path or `use` of `tokio::net` or `std::net::{TcpStream, TcpListener, UdpSocket}` in relay-core, or a glob that brings one in, in every cfg branch and macro input | `cargo xtask lint-sources` |

No fixture: the scan's own tests hold it.

## Errors are returned, not panicked (GLOBAL-03)

| Check | Where |
|---|---|
| `unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented` and `dbg_macro` denied (forbidden in relay-core); the panicking ones not applied to tests (`clippy.toml`) | `Cargo.toml`, `[workspace.lints.clippy]`; relay-core's `Cargo.toml`, `[lints.clippy]`; `clippy.toml` |
| Clippy's `all` and `pedantic` groups, run with `-D warnings` | the same; `cargo xtask gate`'s clippy step |

A pedantic lint that proves noise is turned off by name, in a pull request that
says why.

Fixtures: `unwrap`, `expect`, `panic`, `todo`, `unimplemented`, `dbg`.

## No suppression

No relay code may lower a lint the workspace holds, or hide code from clippy.

| Check | Where |
|---|---|
| In relay-core, `disallowed_types`, `disallowed_methods`, `unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented` and `dbg_macro` are `forbid`, as `unsafe_code` is in every member but relay-native: an `allow` or `expect` of one, however it is written or generated (a raw identifier, a macro, a file the scan does not read), is compile error E0453 (Jeff, q4). Cargo cannot raise a workspace lint for one member, so relay-core's `[lints]` is the workspace's written out with those eight at `forbid` | relay-core's `Cargo.toml`, `[lints]`; `cargo xtask check-pins` finds relay-core by its package name, wherever it sits, holds its table to `Cargo.toml`'s `[workspace.lints]` with the eight and `unsafe_code` at `forbid`, and fails when no member is named `relay-core` |
| In relay-native, and in xtask, the same eight are `deny`, so that a dependency's macro may allow one in its own expansion (clap's derive emits `allow(clippy::restriction)`, tokio's attribute macros `allow(clippy::expect_used)`), which `forbid` makes E0453 (Jeff, q4). An `allow` or `expect` of one written in relay-native's source fails the scan, in the next row | `Cargo.toml`, `[workspace.lints.clippy]`, the table those crates have; `cargo xtask check-pins` fails when one of the eight is missing from it or set below `deny` |
| An `allow` or `expect` naming a clippy lint, `unsafe_code` or `warnings` (what holds clippy's `all` and `pedantic` groups, which are `warn` under `-D warnings`), written as a raw identifier or not, in an attribute, inside `cfg_attr`, or in a macro's input; `clippy::msrv`, which sets the version clippy lints an item for; and a `cfg` or `cfg_attr` whose condition names `clippy`, which compiles code that clippy never sees. In every `.rs` file under `crates/*/src/`, in every cfg branch, but the one `allow(unsafe_code)` "No `unsafe`" names | `cargo xtask lint-sources` |
| No `clippy.toml` but the root's, xtask's and the init's, and no `.clippy.toml`, in any member's directory or above it: clippy reads the nearest, which would replace the root's bans | `cargo xtask check-pins` |
| `.cargo/config.toml` holds the `xtask` alias and nothing else, and `.cargo/config` does not exist: any other key (`rustflags`, `[env]`'s `CLIPPY_CONF_DIR`, a `rustc-wrapper`) can change what rustc or clippy enforces | the same |

A build script, which could set the environment clippy reads for its crate,
may not exist in a relay crate ("No build scripts").

Not checked: an `allow` the scan does not read. That is one a procedural
macro builds from strings, and one in a file outside `crates/*/src/` that a
crate compiles: by `#[path = "../extra.rs"]`, by `include!`, or as a `[lib]`
or `[[bin]]` path its manifest sets. In relay-core such an `allow` can lower
only the `warn` lints, clippy's groups; in relay-native it can lower the
eight denied ones too, which is what `deny` there costs (Jeff, q4).

Fixtures: `allow-forbidden` (clippy, E0453 for each of the eight, under the
table check-pins holds relay-core to); the clippy cases of the sections
above, which lint-fixtures compiles under the workspace's table, relay-native's
but for `unsafe_code`; `pins/workspace-lints` (the workspace's table without
one of the eight, and with one at `allow`; and `unsafe_code` at `deny` in it
and in relay-core's); `pins/core-lints` (relay-core,
moved to `crates/core`, with the workspace's lints); `pins/no-core` (no
member named `relay-core`);
`sources/lint_allow.rs`, `sources/lint_expect_cfg_attr.rs`,
`sources/lint_allow_raw.rs`, `sources/lint_allow_macro.rs`,
`sources/clippy_msrv.rs`, `sources/cfg_not_clippy.rs`; `pins/clippy-toml`,
`pins/cargo-config`.

## No build scripts

A build script is code that runs on the building machine at build time, and
cargo obeys what it prints: it can set the environment rustc and clippy read
for its crate (`cargo::rustc-env=CLIPPY_CONF_DIR=...` points clippy at a
configuration without the bans), add link arguments and set cfgs. No relay
crate has one. A build script is a security-sensitive option: one is proposed
only where it is clearly the correct, best-practice way to build a feature,
with the prior art and the reasoning attached, and adding one is a change to
the relay's design.

| Check | Where |
|---|---|
| A `build.rs` beside a relay crate's `Cargo.toml`, which cargo runs unless told otherwise, and a `package.build` key in it, which names a build script elsewhere or turns cargo's detection on or off | `cargo xtask check-pins` |

Fixtures: `pins/build-script` (a `build.rs`, and a `package.build` key).

## Dependencies are locked and admitted

| Check | Where |
|---|---|
| `Cargo.lock` committed, and every cargo command passes `--locked` | `cargo xtask check-pins` (the lock file exists); `xtask/`, `.cargo/config.toml`, `.github/workflows/ci.yml` (no fixture: it is how the commands are written) |
| Advisories, yanked versions included | `deny.toml`, `[advisories]` (no fixture: what they flag is the advisory database of the day) |
| Licences: Apache-2.0, MIT, BSD-2-Clause, BSD-3-Clause, ISC, 0BSD, Zlib, Unicode-3.0 | `deny.toml`, `[licenses]` |
| Pure Rust: `openssl`, `openssl-sys`, `native-tls`, `cmake`, `bindgen`, `pkg-config` and `cc` banned; one version of each crate but the one named below; no wildcard version but a path dependency of an unpublished crate | `deny.toml`, `[bans]` |
| crates.io only; no git source | `deny.toml`, `[sources]` |

One crate is admitted at a second version: `bitflags` 1.3.2, which smoltcp
0.14.0, relay-core's frame stack, depends on, beside the bitflags 2 of nix
and netlink-packet-route (Jeff, m3-relay-host-mode q2). It is one named
`skip` entry in `deny.toml`, whose comment says why the old version is safe
to keep: a feature-complete, macro-only crate with no dependencies, no
`unsafe` in what it generates and no advisory, whose types never cross
between smoltcp and nix. It goes when a smoltcp release moves to bitflags 2.
Every other crate is held to one version.

The graph cargo-deny checks covers every target the relay's forms and its
tooling are built for: the two musl Linux targets,
`aarch64-apple-darwin`, for xtask and what its tests use alone, and
`x86_64-pc-windows-msvc`; and every feature, so nothing banned waits behind
one that a later build turns on.

Fixtures: `deny/banned` and `deny/banned-feature` (`banned`), `deny/duplicate`
(`duplicate`), `deny/wildcard` (`wildcard`), `deny/git-source`
(`source-not-allowed`), `deny/licence` (`rejected`).

## The appliance's init

`appliance/init` (`relay-init`) is the first process of the relay's VM. It
does what the relay may not: it mounts the kernel's file systems, reads the
image's modules, the kernel's log and the kernel command line, writes kernel
settings, opens sockets for DHCP, netlink and the one datagram that announces
the upstream address, and starts one process, the relay. So the
filesystem and process bans, and relay-core's on sockets, do not hold it,
and it is no relay code: no relay crate may depend on it, and it is in no
form of the relay but the appliance. Everything else here holds it, since it
runs as root before the firewall stands: it has no `unsafe`, returns its
errors (a panic in PID 1 ends the kernel), lowers no lint, has no build
script and adds no crate to the lock file.
On the Hyper-V variant it also mounts the relay seed's CD read-only, reads
one file of it, at most 4 KiB, and unmounts it before any link is up
(docs/running.md, "The Hyper-V variant").

| Check | Where |
|---|---|
| It is the one member outside `crates/` beside the tooling, by its directory, and no relay crate depends on it | `cargo xtask check-pins` |
| The workspace's lints, `unsafe_code = "forbid"` and the panicking calls denied, under a `clippy.toml` of its own that has no bans and is otherwise the root's | the same; `cargo xtask gate`'s clippy step |
| No `unsafe`, feature gate, `allow` or `expect` of a lint, or `cfg` that names `clippy`, in every cfg branch and macro input of `appliance/init/src/` | `cargo xtask lint-sources` |
| No build script | `cargo xtask check-pins` |
| Its dependencies are the lock file's | `deny.toml`; `cargo xtask gate`'s cargo-deny step |
| Its firewall is `appliance/firewall.nft`, as the kernel compiles both, and does what that file says (no fixture) | `cargo xtask appliance check-firewall`, in CI's `images` job |
| A boot that cannot finish powers the VM off, and so does a relay that exits, where the kernel has a power-off; on `x86_64` with none, the VM is reset instead (no fixture) | `cargo xtask appliance check`, in CI's `images` and `appliance` jobs |
| Which of the two the kernel's log gives | `appliance/init/src/end.rs`'s tests, in `cargo xtask gate` |
| It sends no IPv6, which no rule of the firewall is of (no fixture) | the same, by a capture of both links |
| It announces a static upstream address, by an ARP request from it for its gateway, so the host need not ask (no fixture) | the same, by a capture of the upstream link |
| IPv6 is off before a link is up, and forwarding is on only once the firewall stands (no fixture) | `appliance/init/src/boot.rs`'s test of the order, in `cargo xtask gate` |
| The relay seed's CD is unmounted before its keys are returned, after every refusal too, so before any link is up (no fixture) | `appliance/init/src/seed.rs`'s tests, in `cargo xtask gate` |

Fixtures: `pins/init-dependency` (a relay crate that depends on it);
`sources/init-allow` (an `allow` in its source, beside a file read and a
process started, which must not be reported).

## The toolchain and the tools are pinned in one place

| Check | Where |
|---|---|
| `rust-toolchain.toml` names `pins.toml`'s host channel, and no legacy `rust-toolchain` file, which rustup reads in its place, exists | `cargo xtask check-pins` |
| A workflow names no toolchain, and installs no tool, at a version `pins.toml` does not give (no fixture: xtask's unit tests) | the same |
| Every member sits under `crates/` (or is `xtask`, `lint-fixtures` or `appliance/init`) and has `[lints] workspace = true` (relay-core: the table "No suppression" gives) and `publish.workspace = true`; every path package in `Cargo.lock` is such a member, by name and version, which together name one path package (cargo refuses two that share both); and no relay crate depends on `xtask`, `lint-fixtures` or `relay-init`, read from `Cargo.lock`'s dependency lists by name and version the same way | the same |
| The Go modules that drive a relay (the five suites of `conformance/` that run against one, `parity/driver` and `bench`) name one harness. The two suites of a release, `relay-release-forms` and `relay-shape-linux-vm`, may each name another: they run on a release's files, and no driver or other suite runs beside them (no fixture: xtask's unit tests) | `cargo xtask check-pins` |

Fixtures: `pins/toolchain-mismatch`, `pins/legacy-toolchain`,
`pins/member-lints`, `pins/member-publish`, `pins/member-outside-crates`,
`pins/implicit-member`, `pins/path-package-named-like-member`,
`pins/tooling-dependency`, `pins/init-dependency`.
