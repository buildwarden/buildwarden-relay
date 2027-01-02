//! `unimplemented!`: clippy's `unimplemented`.

pub fn case(fail: bool) {
    if fail {
        unimplemented!();
    }
}
