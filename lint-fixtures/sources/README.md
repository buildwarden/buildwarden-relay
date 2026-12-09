# Source-scan fixtures

Each file is scanned by `cargo xtask lint-fixtures` as if it were under
`crates/*/src/` (as relay-core's where its case says so), and must be
reported for the one thing its first comment names. They are never compiled.
