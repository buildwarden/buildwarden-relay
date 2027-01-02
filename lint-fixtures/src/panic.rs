//! `panic!`: clippy's `panic` (GLOBAL-03).

pub fn case(fail: bool) {
    if fail {
        panic!("failed");
    }
}
