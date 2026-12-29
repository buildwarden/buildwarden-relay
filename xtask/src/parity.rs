//! `cargo xtask parity`: the differential run against the Go relay
//! (the relay's M2 design, Tests, UC4). `parity/` holds two Go modules and
//! the two relays' target files:
//!
//! - `parity/gorelay` requires buildwarden at the pseudo-version of the one
//!   commit pins.toml names under `[parity]`; from it the Go relay is built
//!   (`CGO_ENABLED=0`).
//! - `parity/driver` requires the conformance harness at the version the
//!   pins of the suites that run against a relay require (a release's suites
//!   may require another), and drives the scenario into each relay through
//!   it.
//!
//! The metadata schemas are those of the ledger format's pins,
//! `conformance/ledger`: the specification this relay is held to, and not what
//! the Go relay's commit carries.
//!
//! `parity build`, unprivileged, stages the Rust relay as `conformance
//! build` does, builds the Go relay to `target/parity/relay-go`, vets, tests
//! and builds the driver to `target/parity/bin/parity`, and copies the
//! schemas to `target/parity/specs`. `parity run`, as root, runs the driver
//! against the two targets of `parity/targets/`, `go-vm.toml` and
//! `rust-vm.toml`, with no cargo, rustup or `go build` in it. `parity` alone does both. `check-pins` holds
//! both modules, the throughput driver's (`bench/go.mod`) and the ledger
//! format's pins to what each must name ([`pin_problems`]).

use std::path::Path;

use crate::Result;
use crate::cmd::Cmd;
use crate::conformance::{
    LEDGER, LEDGER_SPECS, RELEASE_SUITES, SPECS, ledger_pins_problem, pseudo_commit, suites,
};
use crate::pins::{Problem, read_toml};

/// The module the Go relay comes from.
const BUILDWARDEN: &str = "github.com/buildwarden/buildwarden";

pub fn build(root: &Path) -> Result {
    let problems = pin_problems(root)?;
    if let Some(problem) = problems.first() {
        return Err(problem.to_string());
    }
    crate::relay::stage(root)?;
    build_go_relay(root)?;

    let out = root.join("target/parity");

    let driver = root.join("parity/driver");
    for args in [&["vet", "./..."][..], &["test", "./..."][..]] {
        Cmd::new("go", &driver)
            .env("GOWORK", "off")
            .args(args)
            .run()?;
    }
    Cmd::new("go", &driver)
        .env("GOWORK", "off")
        .args(["build", "-buildvcs=false", "-o"])
        .args([out.join("bin/parity").as_os_str()])
        .args(["."])
        .run()
        .map_err(|e| format!("{e}: the parity driver does not build"))?;
    println!(
        "parity: built the driver at {}",
        out.join("bin/parity").display()
    );

    stage_schemas(root, &out.join("specs"))
}

/// Copies the schemas of the ledger format, at the versions its pins name, to
/// `staged`. Each of its directories but the wire format's must have one, so
/// that no record goes unchecked because a pin brought nothing.
fn stage_schemas(root: &Path, staged: &Path) -> Result {
    if staged.exists() {
        std::fs::remove_dir_all(staged)
            .map_err(|e| format!("cannot remove {}: {e}", staged.display()))?;
    }
    let pins = root.join("conformance").join(LEDGER);
    // Nothing is built from these modules, so nothing else has fetched them.
    Cmd::new("go", &pins)
        .env("GOWORK", "off")
        .args(["mod", "download"])
        .run()?;
    let mut copied = 0;
    for name in LEDGER_SPECS {
        let module = Cmd::new("go", &pins)
            .env("GOWORK", "off")
            .args(["list", "-m", "-f", "{{.Dir}}", &format!("{SPECS}/{name}")])
            .read()?;
        let schemas = copy_schemas(Path::new(module.trim()), &staged.join(name))?;
        if schemas == 0 && name != "build-ledger" {
            return Err(format!(
                "{SPECS}/{name}, as conformance/{LEDGER}/go.mod pins it, holds no *.schema.json"
            ));
        }
        copied += schemas;
    }
    println!(
        "parity: copied {copied} schemas of conformance/{LEDGER}'s pins to {}",
        staged.display()
    );
    Ok(())
}

/// Builds the Go relay, to `target/parity/relay-go`.
pub fn build_go_relay(root: &Path) -> Result {
    let out = root.join("target/parity");
    Cmd::new("go", &root.join("parity/gorelay"))
        .env("GOWORK", "off")
        .env("CGO_ENABLED", "0")
        .args(["build", "-buildvcs=false", "-o"])
        .args([out.join("relay-go").as_os_str()])
        .args([&format!("{BUILDWARDEN}/cmd/relay")])
        .run()
        .map_err(|e| format!("{e}: the Go relay does not build from parity/gorelay"))?;
    println!(
        "parity: built the Go relay at {}",
        out.join("relay-go").display()
    );
    Ok(())
}

pub fn run(root: &Path) -> Result {
    Cmd::new(
        &root.join("target/parity/bin/parity").display().to_string(),
        root,
    )
    .args(["-go", "parity/targets/go-vm.toml"])
    .args(["-rust", "parity/targets/rust-vm.toml"])
    .args(["-schemas", "target/parity/specs"])
    .run()
}

/// Copies every `*.schema.json` under from to the same path under to, and
/// returns how many it copied. The copies are new files: the module cache's
/// are read-only.
fn copy_schemas(from: &Path, to: &Path) -> Result<usize> {
    let entries =
        std::fs::read_dir(from).map_err(|e| format!("cannot read {}: {e}", from.display()))?;
    let mut copied = 0;
    for entry in entries.filter_map(std::result::Result::ok) {
        let path = entry.path();
        let name = entry.file_name();
        if path.is_dir() {
            copied += copy_schemas(&path, &to.join(&name))?;
        } else if name.to_string_lossy().ends_with(".schema.json") {
            std::fs::create_dir_all(to)
                .map_err(|e| format!("cannot create {}: {e}", to.display()))?;
            let bytes =
                std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            std::fs::write(to.join(&name), bytes)
                .map_err(|e| format!("cannot write {}: {e}", to.join(&name).display()))?;
            copied += 1;
        }
    }
    Ok(copied)
}

/// The modules that drive a relay through the harness, but the suites'.
const DRIVERS: [&str; 2] = ["parity/driver/go.mod", "bench/go.mod"];

/// What is wrong with parity/'s two modules, bench/'s and the ledger format's
/// pins, if anything: the Go relay's must name pins.toml's buildwarden commit,
/// each driver's must require the harness as the suites' pins do
/// ([`driver_problem`]), and the ledger's must pin all ten of its directories
/// ([`ledger_pins_problem`]).
pub fn pin_problems(root: &Path) -> Result<Vec<Problem>> {
    let commit = read_toml(&root.join("pins.toml"))?
        .get("parity")
        .and_then(|t| t.get("buildwarden"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
        .ok_or("pins.toml has no string buildwarden under [parity]: it names the commit the parity run builds the Go relay from")?;
    let read = |path: &str| {
        std::fs::read_to_string(root.join(path)).map_err(|e| format!("cannot read {path}: {e}"))
    };
    let mut problems = Vec::new();
    if let Some(text) = gorelay_problem(&read("parity/gorelay/go.mod")?, &commit) {
        problems.push(Problem {
            file: "parity/gorelay/go.mod".into(),
            text,
        });
    }
    let ledger = format!("conformance/{LEDGER}/go.mod");
    if let Some(text) = ledger_pins_problem(&read(&ledger)?) {
        problems.push(Problem { file: ledger, text });
    }
    let mut pins = Vec::new();
    for suite in suites(&root.join("conformance"))? {
        let go_mod = read(&format!("conformance/{suite}/go.mod"))?;
        pins.push((suite, go_mod));
    }
    for driver in DRIVERS {
        if let Some(text) = driver_problem(&read(driver)?, &pins) {
            problems.push(Problem {
                file: driver.into(),
                text,
            });
        }
    }
    Ok(problems)
}

/// What is wrong with a driver's module beside the suites' pins, each a suite
/// and its go.mod, if anything: it names the harness as each suite that runs
/// against a relay does. The suites of a release may each name another: they
/// drive no relay a driver drives.
fn driver_problem(go_mod: &str, pins: &[(String, String)]) -> Option<String> {
    let named = harness_lines(go_mod);
    pins.iter()
        .filter(|(suite, _)| !RELEASE_SUITES.contains(&suite.as_str()))
        .find_map(|(suite, pin)| {
            let pinned = harness_lines(pin);
            (!pinned.is_empty() && pinned != named).then(|| format!(
                "names the harness as {named:?}, and conformance/{suite}/go.mod as {pinned:?}: the driver requires the harness the pins of a relay's suites require"
            ))
        })
}

/// What is wrong with the Go relay's module, if anything: it carries no
/// replace line, and requires buildwarden at a pseudo-version whose hash is
/// the start of the commit pins.toml names.
fn gorelay_problem(go_mod: &str, commit: &str) -> Option<String> {
    if commit.len() != 40 || !commit.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')) {
        return Some(format!(
            "pins.toml's [parity] buildwarden is {commit:?}, not a full commit (40 lower-case hex digits)"
        ));
    }
    let mut version = None;
    for line in entries(go_mod) {
        let words: Vec<&str> = line.split_whitespace().collect();
        if words.first() == Some(&"replace") {
            return Some(format!(
                "carries a replace line ({line}): the Go relay is built from buildwarden at one commit, which its requirement names"
            ));
        }
        if let [BUILDWARDEN, v] = words.as_slice() {
            version = Some(*v);
        }
    }
    let Some(version) = version else {
        return Some(format!("does not require {BUILDWARDEN}"));
    };
    match pseudo_commit(version) {
        Some(hash) if commit.starts_with(hash) => None,
        Some(hash) => Some(format!(
            "requires {BUILDWARDEN} at {version}, commit {hash}, and pins.toml's [parity] buildwarden is {commit}: move one to the other"
        )),
        None => Some(format!(
            "requires {BUILDWARDEN} at {version}, which is not a pseudo-version: the Go relay is built from the commit pins.toml names under [parity]"
        )),
    }
}

/// A go.mod's directives and block entries, one per line, without comments
/// and with a single-line `require` reduced to its entry.
pub fn entries(go_mod: &str) -> impl Iterator<Item = &str> {
    go_mod
        .lines()
        .map(|line| line.split("//").next().unwrap_or_default().trim())
        .map(|line| line.strip_prefix("require ").unwrap_or(line).trim())
        .filter(|line| !line.is_empty())
}

/// The lines of a go.mod that name the harness: its requirement and its
/// replace line, spaced as single spaces.
fn harness_lines(go_mod: &str) -> Vec<String> {
    let harness = format!("{SPECS}/conformance");
    entries(go_mod)
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .filter(|words| match words.as_slice() {
            ["replace", module, ..] | [module, _] => *module == harness,
            _ => false,
        })
        .map(|words| words.join(" "))
        .collect()
}

/// The version of the harness a go.mod resolves to: its replace line's when
/// it has one, else its requirement's.
pub fn harness_version(go_mod: &str) -> String {
    harness_lines(go_mod)
        .last()
        .and_then(|line| line.rsplit(' ').next())
        .unwrap_or_default()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "480069a287922c760d3c7f17e5a5018a4edf2841";

    const GORELAY: &str = "module github.com/buildwarden/buildwarden-relay/parity/gorelay

go 1.26.3

tool github.com/buildwarden/buildwarden/cmd/relay

require (
	github.com/buildwarden/buildwarden v0.7.0-dev.5.0.20261210185521-480069a28792 // indirect
	golang.org/x/sys v0.47.0 // indirect
)
";

    #[test]
    fn the_pinned_commit_passes() {
        assert_eq!(gorelay_problem(GORELAY, COMMIT), None);
    }

    #[test]
    fn another_commit_fails() {
        let other = COMMIT.replace("480069a2", "480069a3");
        let problem = gorelay_problem(GORELAY, &other).unwrap();
        assert!(problem.contains("commit 480069a28792"), "{problem}");
    }

    #[test]
    fn a_short_commit_in_the_pins_fails() {
        let problem = gorelay_problem(GORELAY, "480069a28792").unwrap();
        assert!(problem.contains("not a full commit"), "{problem}");
    }

    #[test]
    fn a_release_or_no_requirement_fails() {
        let release = GORELAY.replace("v0.7.0-dev.5.0.20261210185521-480069a28792", "v0.7.0");
        assert!(
            gorelay_problem(&release, COMMIT)
                .unwrap()
                .contains("not a pseudo-version")
        );
        let none = GORELAY.replace(
            "github.com/buildwarden/buildwarden v",
            "example.com/other v",
        );
        assert!(
            gorelay_problem(&none, COMMIT)
                .unwrap()
                .contains("does not require")
        );
    }

    #[test]
    fn a_replace_line_fails() {
        let replaced =
            format!("{GORELAY}\nreplace github.com/buildwarden/buildwarden => ../../buildwarden\n");
        assert!(
            gorelay_problem(&replaced, COMMIT)
                .unwrap()
                .contains("replace line")
        );
    }

    /// Each suite in turn at another harness than the driver and the rest: a
    /// relay's is refused, by name, and only a release's own are let be.
    #[test]
    fn only_a_releases_suites_may_name_another_harness() {
        let at = |version: &str| format!("require {SPECS}/conformance {version}\n");
        let relays = [
            "bootstrap-config",
            "collector-inputs",
            "collector-outputs",
            "relay-claim",
            "relay-guest-api",
        ];
        let releases = crate::conformance::RELEASE_SUITES;
        let pins = |moved: &str| -> Vec<(String, String)> {
            relays
                .iter()
                .chain(&releases)
                .map(|suite| {
                    let version = if *suite == moved { "v0.4.0" } else { "v0.3.0" };
                    ((*suite).to_owned(), at(version))
                })
                .collect()
        };
        let driver = at("v0.3.0");
        assert_eq!(driver_problem(&driver, &pins("")), None);
        for suite in relays {
            let problem = driver_problem(&driver, &pins(suite)).unwrap();
            assert!(
                problem.contains(&format!("conformance/{suite}/go.mod")),
                "{problem}"
            );
        }
        for suite in releases {
            assert_eq!(driver_problem(&driver, &pins(suite)), None, "{suite}");
        }
    }

    #[test]
    fn the_harness_lines_are_its_requirement_and_replace() {
        let pin = "require (
	github.com/buildwarden/buildwarden-specs/conformance v0.3.0-dev.3 // indirect
	github.com/buildwarden/buildwarden-specs/conformance-extra v0.1.0
)

replace github.com/buildwarden/buildwarden-specs/conformance v0.3.0-dev.3 => github.com/buildwarden/buildwarden-specs/conformance v0.3.0-dev.2.0.20261210221924-a1b7a9bcb14f
";
        assert_eq!(
            harness_lines(pin),
            [
                "github.com/buildwarden/buildwarden-specs/conformance v0.3.0-dev.3",
                "replace github.com/buildwarden/buildwarden-specs/conformance v0.3.0-dev.3 => github.com/buildwarden/buildwarden-specs/conformance v0.3.0-dev.2.0.20261210221924-a1b7a9bcb14f",
            ]
        );
        let single = "require github.com/buildwarden/buildwarden-specs/conformance v0.3.0\n";
        assert_eq!(
            harness_lines(single),
            ["github.com/buildwarden/buildwarden-specs/conformance v0.3.0"]
        );
        assert_eq!(
            harness_version(pin),
            "v0.3.0-dev.2.0.20261210221924-a1b7a9bcb14f"
        );
        assert_eq!(harness_version(single), "v0.3.0");
    }
}
