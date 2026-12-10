# Source-scan fixtures

Each file is scanned by `cargo xtask lint-fixtures` as if it were under
`crates/*/src/` (as relay-core's where its case says so), and must be
reported for the one thing its first comment names. They are never compiled.

`core-moved/` is a tree, scanned as lint-sources scans the root: its
`crates/core` is relay-core by its package name, so the feature gate in its
`lib.rs` must be reported.
