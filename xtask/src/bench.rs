//! `cargo xtask bench`: the throughput of the relay's forms, side by side
//! (bench/README.md). Linux only: a form that is a VM is timed under KVM.
//!
//! `bench build`, unprivileged, builds every form of the host's
//! architecture: the static relay, the Go relay and the appliance; it vets, tests and builds the driver, `bench/`, to
//! `target/bench/bin/bench`, and writes what it built to
//! `target/bench/versions`. `bench run`, as root, runs the driver, with no
//! cargo, rustup or `go build` in it; the driver refuses a host without
//! `/dev/kvm`, prints the table and writes it to `target/bench/`.

use std::path::Path;

use crate::Result;
use crate::cmd::Cmd;
use crate::pins::read_toml;

pub fn build(root: &Path) -> Result {
    host()?;
    if let Some(problem) = crate::parity::pin_problems(root)?.first() {
        return Err(problem.to_string());
    }
    let out = root.join("target/bench");
    crate::relay::stage(root)?;
    crate::parity::build_go_relay(root)?;
    crate::appliance::build(root, None)?;

    let driver = root.join("bench");
    let exe = out.join("bin/bench");
    for args in [
        &["vet", "./..."][..],
        &["test", "./..."],
        &[
            "build",
            "-buildvcs=false",
            "-o",
            &exe.display().to_string(),
            ".",
        ],
    ] {
        Cmd::new("go", &driver)
            .env("GOWORK", "off")
            .args(args)
            .run()?;
    }
    let commit = Cmd::new("git", root)
        .args([
            "describe",
            "--always",
            "--abbrev=40",
            "--exclude=*",
            "--dirty",
        ])
        .read()?;
    let go = read_toml(&root.join("pins.toml"))?
        .get("parity")
        .and_then(|t| t.get("buildwarden"))
        .and_then(toml::Value::as_str)
        .unwrap_or_default()
        .to_string();
    let harness = std::fs::read_to_string(driver.join("go.mod"))
        .map_err(|e| format!("cannot read bench/go.mod: {e}"))
        .map(|text| crate::parity::harness_version(&text))?;
    let lines = [
        format!("buildwarden-relay: {}", commit.trim()),
        format!("Go relay (buildwarden): {go}"),
        format!("harness: {harness}"),
    ];
    let versions = out.join("versions");
    std::fs::write(&versions, lines.join("\n") + "\n")
        .map_err(|e| format!("cannot write {}: {e}", versions.display()))?;
    println!("bench: built every form and the driver, target/bench/bin/bench");
    Ok(())
}

pub fn run(root: &Path) -> Result {
    host()?;
    let driver = root.join("target/bench/bin/bench");
    if !driver.exists() {
        return Err(
            "target/bench/bin/bench is not built: run `cargo xtask bench build` first".into(),
        );
    }
    Cmd::new(&driver.display().to_string(), root)
        .args(["-versions", "target/bench/versions", "-out", "target/bench"])
        .run()
}

/// Refuses a host the table is not taken on: its VM's target is `x86_64`'s
/// (`bench/main.go`).
fn host() -> Result {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Ok(()),
        (os, arch) => Err(format!(
            "bench runs on Linux on x86_64, and this host is {os} on {arch}"
        )),
    }
}
