//! A filesystem query through `Path` in code compiled only for Hermit:
//! clippy's `disallowed_methods`, which the Hermit channel's clippy must take
//! from clippy.toml as the host's does.

#[cfg(target_os = "hermit")]
pub fn case(path: &std::path::Path) {
    let _ = path.exists();
}
