# Pin-check fixtures

Each directory is a workspace of its own, never built, which `cargo xtask
lint-fixtures` runs the offline pin check (`cargo xtask check-pins`) on. Each
must be reported for the file and the problem `xtask/src/fixtures.rs` names
for it; its `pins.toml` says, in its first comment, what it holds.
