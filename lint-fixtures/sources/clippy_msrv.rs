// `clippy::msrv` moves the bound `incompatible_msrv` checks for this item.
#[clippy::msrv = "1.100"]
pub fn case(x: u32) -> u32 {
    x.bit_width()
}
