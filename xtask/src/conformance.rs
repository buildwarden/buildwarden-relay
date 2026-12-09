//! `cargo xtask conformance`: the hook that runs the seam specifications'
//! released suites against the relay. Each `conformance/<directory>/go.mod`
//! pins one specification of buildwarden/buildwarden-specs at a release and
//! names its command, `bw-conformance-<directory>`, in a tool directive. This
//! builds each command from its own pin module, with `GOWORK=off`, then runs
//! every suite against each target file in `conformance/targets/` whose `os`
//! names this host's. With no target file the hook is inactive: it says so
//! and passes.

use std::path::Path;

use toml::Value;

use crate::Result;
use crate::cmd::Cmd;
use crate::pins::read_toml;

const SPECS: &str = "github.com/buildwarden/buildwarden-specs";

pub fn run(root: &Path) -> Result {
    let dir = root.join("conformance");
    let suites = suites(&dir)?;
    if suites.is_empty() {
        return Err("conformance/ has no pin module".into());
    }
    for suite in &suites {
        let mod_file = dir.join(suite).join("go.mod");
        let text = std::fs::read_to_string(&mod_file)
            .map_err(|e| format!("cannot read {}: {e}", mod_file.display()))?;
        pin_problem(suite, &text).map_or(Ok(()), |problem| {
            Err(format!("conformance/{suite}/go.mod: {problem}"))
        })?;
    }

    let exe = std::env::consts::EXE_SUFFIX;
    let bin = root.join("target/conformance/bin");
    for suite in &suites {
        let command = format!("{SPECS}/{suite}/cmd/bw-conformance-{suite}");
        let out = bin.join(format!("bw-conformance-{suite}{exe}"));
        Cmd::new("go", &dir.join(suite))
            .env("GOWORK", "off")
            .args(["build", "-buildvcs=false", "-o"])
            .args([out.as_os_str()])
            .args([&command])
            .run()
            .map_err(|e| {
                format!("{e}: bw-conformance-{suite} does not build from its pin module conformance/{suite}")
            })?;
        println!("conformance: built bw-conformance-{suite}");
    }

    let targets = targets(&dir.join("targets"))?;
    if targets.is_empty() {
        println!(
            "conformance: no target in conformance/targets/, so no suite runs; the hook is inactive until the relay has a target"
        );
        return Ok(());
    }
    let host = Cmd::new("go", root).args(["env", "GOOS"]).read()?;
    let host = host.trim();
    let mut failed = Vec::new();
    let mut ran = 0;
    for target in &targets {
        let doc = read_toml(target)?;
        let name = target.file_stem().unwrap_or_default().to_string_lossy();
        let os: Vec<&str> = doc
            .get("os")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if !os.contains(&host) {
            println!(
                "conformance: leaving out {name}: it declares os {os:?}, and this host's is {host}"
            );
            continue;
        }
        ran += 1;
        for suite in &suites {
            println!("== {name}: {suite}");
            let result = Cmd::new(
                &bin.join(format!("bw-conformance-{suite}{exe}"))
                    .display()
                    .to_string(),
                root,
            )
            .args(["run", "-target"])
            .args([target.as_os_str()])
            .run();
            if let Err(e) = result {
                eprintln!("conformance: {e}");
                failed.push(format!("{suite} against {name}"));
            }
        }
    }
    if ran == 0 {
        return Err(format!(
            "no target in conformance/targets/ declares os {host}, so no suite ran"
        ));
    }
    if failed.is_empty() {
        println!("conformance: every suite passed against every target that ran");
        Ok(())
    } else {
        Err(format!("suites failed: {}", failed.join(", ")))
    }
}

/// The pin modules: every directory of conformance/ but targets/.
fn suites(dir: &Path) -> Result<Vec<String>> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    let mut suites: Vec<String> = entries
        .filter_map(std::result::Result::ok)
        .filter(|e| e.path().is_dir() && e.file_name() != "targets")
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    suites.sort();
    Ok(suites)
}

fn targets(dir: &Path) -> Result<Vec<std::path::PathBuf>> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    let mut targets: Vec<_> = entries
        .filter_map(std::result::Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .collect();
    targets.sort();
    Ok(targets)
}

/// What is wrong with a pin module, if anything: it must require its own
/// specification, every module of the specifications repository it requires
/// must be at a version, not a commit, and it may carry no replace line.
fn pin_problem(suite: &str, go_mod: &str) -> Option<String> {
    let mut block = "";
    let mut own = false;
    for line in go_mod.lines() {
        let line = line.split("//").next().unwrap_or_default().trim();
        if line == ")" {
            block = "";
            continue;
        }
        let (directive, rest) = match line.split_once(char::is_whitespace) {
            Some((d, r)) if block.is_empty() => (d, r.trim()),
            _ if !block.is_empty() => (block, line),
            _ => (line, ""),
        };
        if rest == "(" {
            block = directive;
            continue;
        }
        if directive == "replace" && !rest.is_empty() {
            return Some(format!(
                "carries a replace line ({rest}): a pin names a release, as the specifications repository tagged it"
            ));
        }
        if directive == "require" {
            let mut words = rest.split_whitespace();
            let (Some(module), Some(version)) = (words.next(), words.next()) else {
                continue;
            };
            if module == format!("{SPECS}/{suite}") {
                own = true;
            }
            if module.starts_with(&format!("{SPECS}/")) && is_pseudo(version) {
                return Some(format!(
                    "requires {module} at {version}, a commit: pin a release (vX.Y.Z, or -dev.N or -rc.N on a program trunk)"
                ));
            }
        }
    }
    (!own).then(|| format!("does not require its specification, {SPECS}/{suite}"))
}

/// Whether a module version is a pseudo-version, which names a commit:
/// it ends in a fourteen-digit time and a twelve-digit commit hash.
fn is_pseudo(version: &str) -> bool {
    let mut parts = version.rsplitn(3, '-');
    let (Some(hash), Some(time)) = (parts.next(), parts.next()) else {
        return false;
    };
    let time = time.rsplit('.').next().unwrap_or(time);
    hash.len() == 12
        && hash.chars().all(|c| c.is_ascii_hexdigit())
        && time.len() == 14
        && time.chars().all(|c| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIN: &str = "module github.com/buildwarden/buildwarden-relay/conformance/relay-claim

go 1.26.3

tool github.com/buildwarden/buildwarden-specs/relay-claim/cmd/bw-conformance-relay-claim

require (
	github.com/buildwarden/buildwarden-specs/conformance v0.1.0 // indirect
	github.com/buildwarden/buildwarden-specs/relay-claim v0.1.0 // indirect
	golang.org/x/exp v0.0.0-20250711185948-6ae5c78190dc // indirect
)
";

    #[test]
    fn a_release_pin_passes() {
        assert_eq!(pin_problem("relay-claim", PIN), None);
    }

    #[test]
    fn a_pseudo_version_fails() {
        for version in [
            "v0.1.1-0.20261201120000-abcdef012345",
            "v0.0.0-20261201120000-abcdef012345",
            "v0.2.0-dev.1.0.20261201120000-abcdef012345",
        ] {
            let pin = PIN.replace(
                "buildwarden-specs/relay-claim v0.1.0",
                &format!("buildwarden-specs/relay-claim {version}"),
            );
            let problem = pin_problem("relay-claim", &pin).unwrap();
            assert!(problem.contains("a commit"), "{version}: {problem}");
        }
        let harness = PIN.replace(
            "conformance v0.1.0",
            "conformance v0.0.0-20261201120000-abcdef012345",
        );
        assert!(pin_problem("relay-claim", &harness).is_some());
    }

    #[test]
    fn a_pre_release_passes() {
        let pin = PIN.replace("relay-claim v0.1.0", "relay-claim v0.2.0-dev.3");
        assert_eq!(pin_problem("relay-claim", &pin), None);
    }

    #[test]
    fn a_replace_line_fails() {
        for replace in [
            "replace github.com/buildwarden/buildwarden-specs/conformance => ../specs/conformance\n",
            "replace (\n\tgithub.com/buildwarden/buildwarden-specs/conformance v0.1.0 => ../c\n)\n",
        ] {
            let pin = format!("{PIN}\n{replace}");
            let problem = pin_problem("relay-claim", &pin).unwrap();
            assert!(problem.contains("replace"), "{problem}");
        }
    }

    #[test]
    fn a_module_for_another_specification_fails() {
        assert!(
            pin_problem("relay-guest-api", PIN)
                .unwrap()
                .contains("does not require")
        );
    }
}
