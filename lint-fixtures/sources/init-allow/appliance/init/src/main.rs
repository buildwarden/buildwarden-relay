//! A source-scan fixture: the appliance's init may read files and start a
//! process, and may not lower a lint.

#[allow(clippy::unwrap_used)]
fn main() {
    let _ = std::fs::read("/proc/cmdline").unwrap();
    let _ = std::process::Command::new("/sbin/relay").status();
}
