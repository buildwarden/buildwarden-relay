//! `todo!`: clippy's `todo`.

pub fn case(fail: bool) {
    if fail {
        todo!();
    }
}
