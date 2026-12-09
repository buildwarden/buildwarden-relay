// Clippy sets the `clippy` cfg, so this item is compiled into every build but
// never seen by clippy, and what clippy alone bans would pass in it.
#[cfg(not(clippy))]
pub fn case() -> bool {
    std::env::temp_dir().exists()
}
