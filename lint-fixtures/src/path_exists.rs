//! A filesystem query through `Path`: clippy's `disallowed_methods`.

pub fn case(path: &std::path::Path) {
    let _ = path.exists();
}
