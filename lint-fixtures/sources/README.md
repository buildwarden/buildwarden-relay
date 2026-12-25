# Source-scan fixtures

Each file is scanned by `cargo xtask lint-fixtures` as if it were under
`crates/*/src/` (as the appliance's init's where its case says so), and must be
reported for the one thing its first comment names. They are never compiled.

The directories are trees, scanned as lint-sources scans the root, and only
the thing named may be reported.

`unsafe-in-relay/` is a relay file with an `unsafe` block.

`socket-outside-unix/` opens a socket in two relay files: the one in
`crates/relay/src/unix`, the relay's networking directory, may.

`init-allow/` is a tree whose appliance init reads a file, starts a process
and lowers a lint: the first two are the init's to do, so only the `allow`
must be reported.
