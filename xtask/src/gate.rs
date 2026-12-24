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

const STEPS: [Step; 10] = [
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

/// The debug builds of relay-native and of the appliance's init for each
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
                "relay-native",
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

/// On the Hermit channel: for each Hermit target, relay-core built and clippy
/// with `-D warnings` on relay-core and relay-hermit, so code compiled only
/// for Hermit is held to the same lints as the host's; then relay-core's
/// tests on the host. What the host's stable accepts and that nightly does not
/// fails here.
fn hermit(root: &Path) -> Result {
    let pins = Pins::load(root)?;
    require_hermit(root, &pins)?;
    for args in hermit_runs() {
        let mut cmd = Cmd::cargo_on(&pins.hermit, root);
        if let Some((key, value)) = hermit_env(&args) {
            cmd = cmd.env(key, value);
        }
        cmd.args(args).run()?;
    }
    Ok(())
}

/// The target features the aarch64 Hermit build is compiled with: graviola's
/// AES and SHA-2 instructions, which the unikernel cannot detect at run time
/// (design, Decision 5). They are set in the step's own environment, since
/// `.cargo/config.toml` holds only the alias.
pub const AARCH64_HERMIT_RUSTFLAGS: (&str, &str) = (
    "CARGO_TARGET_AARCH64_UNKNOWN_HERMIT_RUSTFLAGS",
    "-C target-feature=+aes,+sha2",
);

/// The environment a hermit run adds: [`AARCH64_HERMIT_RUSTFLAGS`] for a run
/// on the aarch64 target.
fn hermit_env(args: &[&str]) -> Option<(&'static str, &'static str)> {
    args.windows(2)
        .any(|w| w == ["--target", "aarch64-unknown-hermit"])
        .then_some(AARCH64_HERMIT_RUSTFLAGS)
}

/// The cargo commands of the hermit step, in order, each as its arguments.
fn hermit_runs() -> Vec<Vec<&'static str>> {
    let mut runs = Vec::new();
    for target in HERMIT_TARGETS {
        let on = ["--target", target, "-Zbuild-std=std,panic_abort"];
        let dir = ["--target-dir", HERMIT_TARGET_DIR];
        runs.push(
            [
                &["build", "--locked", "--package", "relay-core"][..],
                &on,
                &dir,
            ]
            .concat(),
        );
        runs.push(
            [
                &[
                    "clippy",
                    "--locked",
                    "--package",
                    "relay-core",
                    "--package",
                    "relay-hermit",
                ][..],
                &on,
                &dir,
                &["--", "-D", "warnings"],
            ]
            .concat(),
        );
    }
    runs.push(vec![
        "test",
        "--locked",
        "--package",
        "relay-core",
        "--target-dir",
        HERMIT_TARGET_DIR,
    ]);
    runs
}

/// A channel pins.toml names, and what it is used with.
pub struct Channel<'a> {
    /// What it builds, as a refusal names it.
    pub what: &'static str,
    /// Its name.
    pub name: &'a str,
    /// The components it needs, as `rustup component list` names them.
    pub components: &'static [&'static str],
}

/// The Hermit channel for the gate: rust-src, which `-Zbuild-std` needs, and
/// clippy, which the hermit step runs.
fn hermit_channel(name: &str) -> Channel<'_> {
    Channel {
        what: "Hermit channel",
        name,
        components: &["rust-src", "clippy"],
    }
}

/// Fails, naming the install command, unless the gate's Hermit channel is
/// installed with its components.
pub fn require_hermit(root: &Path, pins: &Pins) -> Result {
    hermit_channel(&pins.hermit).require(root)
}

impl Channel<'_> {
    /// Fails, naming the install command, unless the channel is installed
    /// with its components.
    pub fn require(&self, root: &Path) -> Result {
        let toolchains = Cmd::new("rustup", root)
            .args(["toolchain", "list"])
            .read()
            .map_err(|e| {
                format!(
                    "{e}; install rustup (https://rustup.rs), then run `{}`",
                    self.install()
                )
            })?;
        self.installed(&toolchains)?;
        let components = Cmd::new("rustup", root)
            .args(["component", "list", "--installed", "--toolchain", self.name])
            .read()?;
        self.has_components(&components)
    }

    fn install(&self) -> String {
        format!(
            "rustup toolchain install {} --profile minimal --component {}",
            self.name,
            self.components.join(" --component ")
        )
    }

    /// Whether `rustup toolchain list` lists the channel.
    fn installed(&self, toolchains: &str) -> Result {
        let prefix = format!("{}-", self.name);
        if toolchains.lines().any(|l| l.starts_with(&prefix)) {
            Ok(())
        } else {
            Err(format!(
                "the {} {} (pins.toml) is not installed: run `{}`",
                self.what,
                self.name,
                self.install()
            ))
        }
    }

    /// Whether `rustup component list --installed` lists each component the
    /// channel needs.
    fn has_components(&self, components: &str) -> Result {
        for component in self.components {
            if !components.lines().any(|l| l.starts_with(component)) {
                return Err(format!(
                    "the {} {} has no {component}: run `rustup component add {component} --toolchain {}`",
                    self.what, self.name, self.name
                ));
            }
        }
        Ok(())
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
        let err = hermit_channel(CHANNEL).installed(listed).unwrap_err();
        assert!(err.contains("is not installed"), "{err}");
        assert!(
            err.contains(
                "`rustup toolchain install nightly-2026-02-01 --profile minimal --component rust-src --component clippy`"
            ),
            "{err}"
        );
        let listed = "nightly-2026-02-01-x86_64-unknown-linux-gnu\n";
        assert_eq!(hermit_channel(CHANNEL).installed(listed), Ok(()));
    }

    #[test]
    fn a_missing_rust_src_or_clippy_names_the_install() {
        let err = hermit_channel(CHANNEL)
            .has_components("cargo-x86_64-unknown-linux-gnu\nclippy-x86_64-unknown-linux-gnu\n")
            .unwrap_err();
        assert!(
            err.contains("`rustup component add rust-src --toolchain nightly-2026-02-01`"),
            "{err}"
        );
        let err = hermit_channel(CHANNEL)
            .has_components("cargo-x86_64-unknown-linux-gnu\nrust-src\n")
            .unwrap_err();
        assert!(
            err.contains("`rustup component add clippy --toolchain nightly-2026-02-01`"),
            "{err}"
        );
        assert_eq!(
            hermit_channel(CHANNEL)
                .has_components("cargo\nclippy-x86_64-unknown-linux-gnu\nrust-src\n"),
            Ok(())
        );
    }

    #[test]
    fn the_hermit_step_runs_clippy_for_each_hermit_target() {
        let runs = hermit_runs();
        for target in HERMIT_TARGETS {
            let on = |run: &&Vec<&str>| run.windows(2).any(|w| w == ["--target", target]);
            let build = runs
                .iter()
                .position(|r| on(&r) && r[0] == "build" && r.contains(&"relay-core"));
            let clippy = runs.iter().position(|r| {
                on(&r)
                    && r[0] == "clippy"
                    && r.contains(&"relay-core")
                    && r.contains(&"relay-hermit")
                    && r.contains(&"-Zbuild-std=std,panic_abort")
                    && r.ends_with(&["--", "-D", "warnings"])
            });
            assert!(
                matches!((build, clippy), (Some(b), Some(c)) if b < c),
                "{target}: {runs:?}"
            );
        }
        assert!(runs.iter().all(|r| r.contains(&"--locked")), "{runs:?}");
    }

    #[test]
    fn the_aarch64_hermit_runs_and_only_they_carry_the_target_features() {
        for run in hermit_runs() {
            let aarch64 = run.contains(&"aarch64-unknown-hermit");
            let env = hermit_env(&run);
            assert_eq!(env.is_some(), aarch64, "{run:?}");
            if let Some((key, value)) = env {
                assert_eq!(key, "CARGO_TARGET_AARCH64_UNKNOWN_HERMIT_RUSTFLAGS");
                assert_eq!(value, "-C target-feature=+aes,+sha2");
            }
        }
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
