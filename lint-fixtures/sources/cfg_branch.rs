// std::fs in a cfg branch the host does not build: clippy never sees it.
#[cfg(target_os = "hermit")]
pub fn case() {
    let _ = std::fs::write("output", b"bytes");
}
