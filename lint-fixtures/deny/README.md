# cargo-deny fixtures

Each directory is a workspace of its own, checked by `cargo xtask
lint-fixtures` with the repository's `deny.toml` and required to fail with
the code its manifest names. xtask copies it under `target/` first, so the
lock file cargo writes stays out of the tree.
