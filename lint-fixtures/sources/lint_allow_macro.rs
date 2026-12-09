// An `allow` passed to a macro that makes it an attribute: no `#[allow` is
// written, so the scan reads it in the macro's input.
macro_rules! level {
    ($a:meta) => {
        #[$a]
        pub fn case(x: u8) -> u8 {
            x
        }
    };
}
level!(allow(warnings));
