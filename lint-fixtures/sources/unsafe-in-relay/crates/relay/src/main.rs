//! A source-scan fixture: an `unsafe` block in a relay file.

fn main() {
    let byte = 7u8;
    let at = std::ptr::from_ref(&byte);
    let _ = unsafe { *at };
}
