//! The temporary directory: clippy's `disallowed_methods`.

pub fn case() {
    let _ = std::env::temp_dir();
}
