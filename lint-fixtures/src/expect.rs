//! `expect`: clippy's `expect_used` (GLOBAL-03).

pub fn case(value: Option<u8>) {
    let _ = value.expect("a value");
}
