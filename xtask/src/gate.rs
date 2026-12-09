//! `cargo xtask gate`: every check, in order, stopping at the first failure
//! and naming the step that failed. A tool the gate needs and cannot find is
//! a failure that names the command installing it, never a skipped step.

use std::path::Path;

use crate::cmd::Cmd;
use crate::pins::Pins;
use crate::{Result, fixtures, pins, sources};

/// The Hermit targets relay-core and relay-hermit are built for.
pub const HERMIT_TARGETS: [&str; 2] = ["x86_64-unknown-hermit", "aarch64-unknown-hermit"];

/// Where the Hermit channel's builds go, apart from the host toolchain's.
pub const HERMIT_TARGET_DIR: &str = "target/hermit";

type Step = (&'static str, fn(&Path) -> Result);

const STEPS: [Step; 8] = [
    ("check-pins", |root| pins::check(root, false)),
    ("fmt", |root| {
        Cmd::cargo(root).args(["fmt", "--all", "--check"]).run()
    }),
    ("clippy", |root| {
        Cmd::cargo(root)
            .args(["clippy", "--workspace", "--all-targets", "--locked"])
            .args(["--", "-D", "warnings"])
            .run()
    }),
    ("lint-sources", sources::run),
    ("lint-fixtures", fixtures::run),
    ("deny", deny),
    ("test", |root| {
        Cmd::cargo(root)
            .args(["test", "--workspace", "--locked"])
            .run()
    }),
    ("hermit", hermit),
];

pub fn run(root: &Path) -> Result {
    for (name, step) in STEPS {
        println!("== gate: {name}");
        step(root).map_err(|e| format!("gate step {name} failed: {e}"))?;
    }
    println!("== gate: every step passed");
    Ok(())
}

/// `cargo deny check`: advisories, bans, licences and sources, with the
/// repository's deny.toml.
fn deny(root: &Path) -> Result {
    let pins = Pins::load(root)?;
    require_deny(root, &pins)?;
    Cmd::cargo(root).args(["deny", "--locked", "check"]).run()
}

/// relay-core built and relay-hermit checked for each Hermit target, and
/// relay-core's tests run on the host, all on the Hermit channel: what the
/// host's stable accepts and that nightly does not fails here.
fn hermit(root: &Path) -> Result {
    let pins = Pins::load(root)?;
    require_hermit(root, &pins)?;
    for target in HERMIT_TARGETS {
        for (verb, package) in [("build", "relay-core"), ("check", "relay-hermit")] {
            Cmd::cargo_on(&pins.hermit, root)
                .args([verb, "--locked", "--package", package])
                .args(["--target", target, "-Zbuild-std=std,panic_abort"])
                .args(["--target-dir", HERMIT_TARGET_DIR])
                .run()?;
        }
    }
    Cmd::cargo_on(&pins.hermit, root)
        .args(["test", "--locked", "--package", "relay-core"])
        .args(["--target-dir", HERMIT_TARGET_DIR])
        .run()
}

/// Fails, naming the install command, unless the Hermit channel is installed
/// with rust-src, which `-Zbuild-std` needs.
pub fn require_hermit(root: &Path, pins: &Pins) -> Result {
    let channel = &pins.hermit;
    let install =
        format!("rustup toolchain install {channel} --profile minimal --component rust-src");
    let toolchains = Cmd::new("rustup", root)
        .args(["toolchain", "list"])
        .read()
        .map_err(|e| format!("{e}; install rustup (https://rustup.rs), then run `{install}`"))?;
    let prefix = format!("{channel}-");
    if !toolchains.lines().any(|l| l.starts_with(&prefix)) {
        return Err(format!(
            "the Hermit channel {channel} (pins.toml) is not installed: run `{install}`"
        ));
    }
    let components = Cmd::new("rustup", root)
        .args(["component", "list", "--installed", "--toolchain", channel])
        .read()?;
    if !components.lines().any(|l| l.starts_with("rust-src")) {
        return Err(format!(
            "the Hermit channel {channel} has no rust-src: run `rustup component add rust-src --toolchain {channel}`"
        ));
    }
    Ok(())
}

/// Fails, naming the install command, unless cargo-deny is installed at the
/// version pins.toml names.
pub fn require_deny(root: &Path, pins: &Pins) -> Result {
    let want = pins.tool("cargo-deny")?;
    let install = format!("cargo install --locked cargo-deny@{want}");
    let output = Cmd::cargo(root).args(["deny", "--version"]).output()?;
    let got = String::from_utf8_lossy(&output.stdout);
    let got = got.trim();
    if !output.status.success() {
        return Err(format!("cargo-deny is not installed: run `{install}`"));
    }
    if got != format!("cargo-deny {want}") {
        return Err(format!(
            "pins.toml names cargo-deny {want}, and `cargo deny --version` says {got}: run `{install}`"
        ));
    }
    Ok(())
}
