//! A filesystem read: clippy's `disallowed_methods` (RELAY-07).

pub fn case(name: &str) {
    let _ = std::fs::read_to_string(name);
}
