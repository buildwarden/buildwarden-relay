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
    let toolchains = Cmd::new("rustup", root)
        .args(["toolchain", "list"])
        .read()
        .map_err(|e| {
            format!(
                "{e}; install rustup (https://rustup.rs), then run `{}`",
                hermit_install(channel)
            )
        })?;
    hermit_installed(channel, &toolchains)?;
    let components = Cmd::new("rustup", root)
        .args(["component", "list", "--installed", "--toolchain", channel])
        .read()?;
    hermit_components(channel, &components)
}

fn hermit_install(channel: &str) -> String {
    format!("rustup toolchain install {channel} --profile minimal --component rust-src")
}

/// Whether `rustup toolchain list` lists the channel.
fn hermit_installed(channel: &str, toolchains: &str) -> Result {
    let prefix = format!("{channel}-");
    if toolchains.lines().any(|l| l.starts_with(&prefix)) {
        Ok(())
    } else {
        Err(format!(
            "the Hermit channel {channel} (pins.toml) is not installed: run `{}`",
            hermit_install(channel)
        ))
    }
}

/// Whether `rustup component list --installed` lists rust-src.
fn hermit_components(channel: &str, components: &str) -> Result {
    if components.lines().any(|l| l.starts_with("rust-src")) {
        Ok(())
    } else {
        Err(format!(
            "the Hermit channel {channel} has no rust-src: run `rustup component add rust-src --toolchain {channel}`"
        ))
    }
}

/// Fails, naming the install command, unless cargo-deny is installed at the
/// version pins.toml names.
pub fn require_deny(root: &Path, pins: &Pins) -> Result {
    let want = pins.tool("cargo-deny")?;
    let output = Cmd::cargo(root).args(["deny", "--version"]).output()?;
    deny_version(
        want,
        output.status.success(),
        &String::from_utf8_lossy(&output.stdout),
    )
}

/// Whether `cargo deny --version`, given whether it ran and what it printed,
/// is the version pins.toml names.
fn deny_version(want: &str, ran: bool, printed: &str) -> Result {
    let install = format!("cargo install --locked cargo-deny@{want}");
    let got = printed.trim();
    if !ran {
        return Err(format!("cargo-deny is not installed: run `{install}`"));
    }
    if got != format!("cargo-deny {want}") {
        return Err(format!(
            "pins.toml names cargo-deny {want}, and `cargo deny --version` says {got}: run `{install}`"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHANNEL: &str = "nightly-2026-02-01";

    #[test]
    fn a_missing_hermit_channel_names_the_install() {
        let listed = "1.100.1-x86_64-unknown-linux-gnu (active)\nnightly-2026-11-04-x86_64-unknown-linux-gnu\n";
        let err = hermit_installed(CHANNEL, listed).unwrap_err();
        assert!(err.contains("is not installed"), "{err}");
        assert!(
            err.contains(
                "`rustup toolchain install nightly-2026-02-01 --profile minimal --component rust-src`"
            ),
            "{err}"
        );
        let listed = "nightly-2026-02-01-x86_64-unknown-linux-gnu\n";
        assert_eq!(hermit_installed(CHANNEL, listed), Ok(()));
    }

    #[test]
    fn a_missing_rust_src_names_the_install() {
        let err = hermit_components(CHANNEL, "cargo-x86_64-unknown-linux-gnu\n").unwrap_err();
        assert!(
            err.contains("`rustup component add rust-src --toolchain nightly-2026-02-01`"),
            "{err}"
        );
        assert_eq!(hermit_components(CHANNEL, "cargo\nrust-src\n"), Ok(()));
    }

    #[test]
    fn cargo_deny_missing_or_at_another_version_names_the_install() {
        let install = "`cargo install --locked cargo-deny@0.22.3`";
        let err = deny_version("0.22.3", false, "").unwrap_err();
        assert!(
            err.contains("is not installed") && err.contains(install),
            "{err}"
        );
        let err = deny_version("0.22.3", true, "cargo-deny 0.22.2\n").unwrap_err();
        assert!(
            err.contains("says cargo-deny 0.22.2") && err.contains(install),
            "{err}"
        );
        let err = deny_version("0.22.3", true, "cargo-deny 0.22.30\n").unwrap_err();
        assert!(err.contains(install), "{err}");
        assert_eq!(deny_version("0.22.3", true, "cargo-deny 0.22.3\n"), Ok(()));
    }
}
