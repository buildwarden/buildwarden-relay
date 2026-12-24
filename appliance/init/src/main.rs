//! PID 1 of the relay's appliance: `relay_init::boot`.

#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
fn main() {
    relay_init::boot::run()
}

/// It is built for Linux alone; elsewhere the workspace still compiles.
#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("relay-init: runs as the first process of a Linux VM only");
    std::process::ExitCode::FAILURE
}
