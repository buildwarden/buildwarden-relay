//! A spawned process: clippy's `disallowed_methods`.

pub fn case() {
    let _ = std::process::Command::new("true").status();
}
