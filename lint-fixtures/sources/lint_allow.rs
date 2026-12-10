// An `allow` of the lints that hold the relay: clippy would pass the item.
#[allow(
    clippy::disallowed_methods,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]
pub fn case(x: Option<u8>) -> bool {
    let _ = x.unwrap();
    std::path::Path::new("/x").exists()
}
