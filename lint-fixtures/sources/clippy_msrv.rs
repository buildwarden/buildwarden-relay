// `clippy::msrv` sets the version clippy lints this item for, so what it says
// of it.
#[clippy::msrv = "1.100"]
pub fn case(x: u32) -> u32 {
    x.bit_width()
}
