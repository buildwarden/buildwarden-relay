//! `dbg!`: clippy's `dbg_macro`.

pub fn case(value: u8) {
    let _ = dbg!(value);
}
