//! A file handle: clippy's `disallowed_types` (RELAY-07).

pub fn case(file: &std::fs::File) {
    let _ = file;
}
