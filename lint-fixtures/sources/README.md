# Source-scan fixtures

Each file is scanned by `cargo xtask lint-fixtures` as if it were under
`crates/*/src/` (as relay-core's where its case says so), and must be
reported for the one thing its first comment names. They are never compiled.

`core-moved/` is a tree, scanned as lint-sources scans the root: its
`crates/core` is relay-core by its package name, so the feature gate in its
`lib.rs` must be reported.

`unsafe-beside-adoption/` is a tree too: its
`crates/relay-native/src/unix/frames.rs` is the file where the scan allows
the frame socket's adoption, and a second `unsafe` beside it must be
reported. `unsafe-beside-packet-socket/` is the same for the packet socket's
opening, in `crates/relay-hermit/src/link.rs`.

`init-allow/` is a tree whose appliance init reads a file, starts a process
and lowers a lint: the first two are the init's to do, so only the `allow`
must be reported.
