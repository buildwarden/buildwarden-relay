//! `unwrap` in code compiled only for Hermit: clippy's `unwrap_used`, which
//! the host's clippy never sees, so the gate runs clippy on the Hermit channel
//! for each Hermit target too.

#[cfg(target_os = "hermit")]
pub fn case(value: Option<u8>) {
    let _ = value.unwrap();
}
