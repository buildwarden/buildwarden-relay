//! `unwrap`: clippy's `unwrap_used` (GLOBAL-03).

pub fn case(value: Option<u8>) {
    let _ = value.unwrap();
}
