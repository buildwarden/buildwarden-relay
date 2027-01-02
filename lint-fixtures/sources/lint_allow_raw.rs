// An `allow` written as a raw identifier: the compiler reads `r#allow` as
// `allow`, so the scan must too.
#[r#allow(clippy::pedantic)]
pub fn case(x: u8) -> u8 {
    x
}
