//! A std API stabilized after the workspace's rust-version (`u32::bit_width`,
//! stable in 1.97): clippy's `incompatible_msrv`.

pub fn case(value: u32) {
    let _ = value.bit_width();
}
