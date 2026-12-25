//! `cargo xtask gate`: every check, in order, stopping at the first failure
//! and naming the step that failed. A tool the gate needs and cannot find is
//! a failure that names the command installing it, never a skipped step.

use std::path::Path;

use crate::cmd::Cmd;
use crate::pins::Pins;
use crate::{Result, fixtures, pins, sources};

type Step = (&'static str, fn(&Path) -> Result);

const STEPS: [Step; 9] = [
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
    ("musl", musl),
    ("macos", macos),
];

pub fn run(root: &Path) -> Result {
    for (name, step) in STEPS {
        println!("== gate: {name}");
        step(root).map_err(|e| format!("gate step {name} failed: {e}"))?;
    }
    println!("== gate: every step passed");
    Ok(())
}

/// The debug builds of the relay and of the appliance's init for each
/// Linux musl target, linked by rust-lld on any host, so that what the
/// conformance targets, the image and the appliance run builds for both
/// architectures.
fn musl(root: &Path) -> Result {
    for triple in MUSL {
        Cmd::cargo(root)
            .env(&linker_variable(triple), "rust-lld")
            .args([
                "build",
                "--locked",
                "-p",
                "relay",
                "-p",
                "relay-init",
                "--target",
                triple,
            ])
            .run()
            .map_err(|e| format!("{e}: `rustup target add {triple}` installs the target"))?;
    }
    Ok(())
}

/// The compile check of xtask, its tests included, for a Mac: it runs the
/// conformance suites there against the relay's image, and no CI job runs on
/// one. A check links nothing, so any host does it.
fn macos(root: &Path) -> Result {
    Cmd::cargo(root)
        .args(["check", "--locked", "-p", "xtask", "--all-targets"])
        .args(["--target", MACOS])
        .run()
        .map_err(|e| format!("{e}: `rustup target add {MACOS}` installs the target"))
}

/// The variable that names cargo's linker for a target.
pub fn linker_variable(triple: &str) -> String {
    format!(
        "CARGO_TARGET_{}_LINKER",
        triple.to_ascii_uppercase().replace('-', "_")
    )
}

/// The musl targets, as rust-toolchain.toml names them.
const MUSL: [&str; 2] = ["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"];

/// The Mac's target, as rust-toolchain.toml names it.
const MACOS: &str = "aarch64-apple-darwin";

/// `cargo deny check`: advisories, bans, licences and sources, with the
/// repository's deny.toml.
fn deny(root: &Path) -> Result {
    let pins = Pins::load(root)?;
    require_deny(root, &pins)?;
    Cmd::cargo(root).args(["deny", "--locked", "check"]).run()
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
