//! A pin-check fixture, never built: a build script cargo finds beside the
//! manifest, which could point clippy at another configuration for crate a.
fn main() {
    println!("cargo::rustc-env=CLIPPY_CONF_DIR=elsewhere");
}
