//! The lint fixtures: one case per thing the relay forbids, each behind its
//! own feature, so that with none this crate compiles to nothing and the
//! workspace-wide commands pass over it. `cargo xtask lint-fixtures` enables
//! each in turn and requires it to fail with its own lint, so a lint that
//! stops firing after a toolchain bump is a failure, not a silence.
//!
//! This crate has the workspace's lints, which relay-native, relay-hermit and
//! xtask inherit. The other cases are beside it: `forbid/` for relay-core's
//! lints, `sources/` for the source scan, `deny/` for cargo-deny and `pins/`
//! for the pin check.

#[cfg(feature = "api-after-msrv")]
pub mod api_after_msrv;
#[cfg(feature = "dbg")]
pub mod dbg;
#[cfg(feature = "env-temp-dir")]
pub mod env_temp_dir;
#[cfg(feature = "expect")]
pub mod expect;
#[cfg(feature = "fs-file")]
pub mod fs_file;
#[cfg(feature = "fs-read")]
pub mod fs_read;
#[cfg(feature = "hermit-path-exists")]
pub mod hermit_path_exists;
#[cfg(feature = "hermit-unwrap")]
pub mod hermit_unwrap;
#[cfg(feature = "panic")]
pub mod panic;
#[cfg(feature = "path-exists")]
pub mod path_exists;
#[cfg(feature = "process-command")]
pub mod process_command;
#[cfg(feature = "syntax-after-msrv")]
pub mod syntax_after_msrv;
#[cfg(feature = "todo")]
pub mod todo;
#[cfg(feature = "unimplemented")]
pub mod unimplemented;
#[cfg(feature = "unsafe-code")]
pub mod unsafe_code;
#[cfg(feature = "unwrap")]
pub mod unwrap;
