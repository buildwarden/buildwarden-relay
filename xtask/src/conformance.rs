//! `cargo xtask conformance`: the hook that runs the seam specifications'
//! released suites against the relay. Each `conformance/<directory>/go.mod`
//! pins one specification of buildwarden/buildwarden-specs at a release (or,
//! while no tag is made for it, at one commit: `INTERIM`) and
//! names its command, `bw-conformance-<directory>`, in a tool directive.
//!
//! `conformance build`, unprivileged, builds relay-native as a static
//! release binary for the host's musl triple, checks that it is static (no
//! `PT_INTERP`, no `DT_NEEDED`), stages it at `target/conformance/relay`,
//! checks that it refuses each malformed launch with exit status 2 before
//! it listens (FORM-29),
//! builds the image `buildwarden-relay:conformance` when a target launches
//! one, and builds each suite's command from its own pin module, with
//! `GOWORK=off`. `conformance run`, as root where the targets need it, runs
//! every suite against each target file in `conformance/targets/` whose
//! `os` names this host's, with no cargo, rustup or `go build` in it; it
//! leaves out an appliance target of another architecture, or one whose
//! appliance is not built. `conformance run -smoke` runs only the smoke set
//! ([`SMOKE`]) against the appliance of the host's architecture.
//! `conformance` alone does both.

use std::path::Path;

use toml::Value;

use crate::Result;
use crate::cmd::Cmd;
use crate::pins::read_toml;

pub const SPECS: &str = "github.com/buildwarden/buildwarden-specs";

/// The image an `oci` target runs.
pub const IMAGE: &str = "buildwarden-relay:conformance";

pub fn build(root: &Path) -> Result {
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
    if !targets.is_empty() {
        crate::relay::stage(root)?;
    }
    let mut oci = false;
    for target in &targets {
        oci |= read_toml(target)?.get("launcher").and_then(Value::as_str) == Some("oci");
    }
    if oci {
        crate::relay::image(root, IMAGE)?;
    }
    Ok(())
}

/// The smoke set (CONTRIBUTING.md, "Test tiers"): the cases `run -smoke`
/// runs against the appliance of the host's architecture, by suite, and
/// whether `aarch64` runs each too. `x86_64` runs them all, under KVM; `aarch64`,
/// whose CI runners emulate, runs one claim to completion.
pub const SMOKE: [(&str, &str, bool); 5] = [
    (
        "relay-claim",
        "a vm-mode relay takes the build_link's relay address and leases its guest address",
        false,
    ),
    (
        "relay-claim",
        "a vm-mode relay claimed without a build_link accepts the claim, or refuses it when its build interface holds no address",
        false,
    ),
    (
        "relay-guest-api",
        "on port 80 a request for another host, in origin or absolute form, over HTTP/1.1 or HTTP/1.0, is proxied to it over HTTP",
        false,
    ),
    (
        "relay-guest-api",
        "a request inside TLS is proxied to the name sent, over HTTPS on port 443, with its Host unchanged",
        false,
    ),
    (
        "relay-guest-api",
        "/exit completes the build with its code: the ledger ends and is sent, then the completion, then 200 and ok",
        true,
    ),
];

/// The smoke cases of suite for an appliance of arch.
pub fn smoke_cases(suite: &str, arch: &str) -> Vec<&'static str> {
    SMOKE
        .iter()
        .filter(|(s, _, every)| *s == suite && (arch == "x86_64" || *every))
        .map(|(_, case, _)| *case)
        .collect()
}

/// The architecture of a qemu target's appliance: the directory its kernel
/// is in, under target/appliance/.
fn appliance_arch(doc: &toml::Table) -> Option<String> {
    let kernel = doc.get("qemu")?.get("kernel")?.as_str()?;
    let mut parts = kernel.rsplit('/');
    parts.next();
    parts.next().map(str::to_string)
}

pub fn run(root: &Path, smoke: bool) -> Result {
    let dir = root.join("conformance");
    let suites = suites(&dir)?;
    let exe = std::env::consts::EXE_SUFFIX;
    let bin = root.join("target/conformance/bin");
    let targets = targets(&dir.join("targets"))?;
    if targets.is_empty() {
        println!(
            "conformance: no target in conformance/targets/, so no suite runs; the hook is inactive until the relay has a target"
        );
        return Ok(());
    }
    // The host's name as Go's GOOS spells it, as target files do.
    let host = match std::env::consts::OS {
        "macos" => "darwin",
        os => os,
    };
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
        let qemu = doc.get("launcher").and_then(Value::as_str) == Some("qemu");
        if smoke && !qemu {
            println!("conformance: leaving out {name}: -smoke runs only the appliance");
            continue;
        }
        let arch = appliance_arch(&doc).unwrap_or_default();
        if qemu {
            let host_arch = crate::appliance::host_arch()?;
            if arch != host_arch {
                println!(
                    "conformance: leaving out {name}: its appliance is {arch:?}, and this host is {host_arch}"
                );
                continue;
            }
            let built = root.join("target/appliance").join(&arch);
            if !built.join("vmlinuz").exists() || !built.join("initramfs").exists() {
                println!(
                    "conformance: leaving out {name}: target/appliance/{arch} is not built; `cargo xtask appliance build` builds it"
                );
                continue;
            }
        }
        ran += 1;
        for suite in &suites {
            let cases = if smoke {
                smoke_cases(suite, &arch)
            } else {
                Vec::new()
            };
            if smoke && cases.is_empty() {
                continue;
            }
            println!("== {name}: {suite}");
            let mut cmd = Cmd::new(
                &bin.join(format!("bw-conformance-{suite}{exe}"))
                    .display()
                    .to_string(),
                root,
            )
            .args(["run", "-target"])
            .args([target.as_os_str()]);
            for case in cases {
                cmd = cmd.args(["-case", case]);
            }
            if let Err(e) = cmd.run() {
                eprintln!("conformance: {e}");
                failed.push(format!("{suite} against {name}"));
            }
        }
    }
    if ran == 0 {
        return Err(if smoke {
            "no appliance of this host's architecture is built, so no smoke case ran; `cargo xtask appliance build` builds it".into()
        } else {
            format!("no target in conformance/targets/ declares os {host}, so no suite ran")
        });
    }
    if failed.is_empty() {
        println!("conformance: every suite passed against every target that ran");
        Ok(())
    } else {
        Err(format!("suites failed: {}", failed.join(", ")))
    }
}

/// The pin modules: every directory of conformance/ but targets/.
pub fn suites(dir: &Path) -> Result<Vec<String>> {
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

/// The one commit of the specifications a pin may name while no tag is made
/// for it (Jeff's relaxed pinning, 2026-12-11): the head of the
/// specifications' pull request of the item that moves the pins,
/// buildwarden-specs#16 (m2-relay-appliance). The commit that moves the pins
/// to tags deletes it, with the allowance in `pin_problem` and its tests,
/// and restores the refusal of every commit and every replace line.
const INTERIM: &str = "da21cc0c2da1";

/// What is wrong with a pin module, if anything: it must require its own
/// specification, at a release; and it may carry no replace line.
///
/// Until m2-relay-core's tags exist, a pin may instead name its one commit,
/// [`INTERIM`]: a module of the specifications repository at a
/// pseudo-version of it, and a replace line that maps a module of it at a
/// version to the same module at a pseudo-version of it, which is how a
/// harness version the branch requires but that has no tag yet is resolved.
/// Any other commit is refused, as a release is asked for.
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
        if directive == "replace"
            && !rest.is_empty()
            && replace_to_commit(rest).as_deref() != Some(INTERIM)
        {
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
            if module.starts_with(&format!("{SPECS}/"))
                && pseudo_commit(version).is_some_and(|commit| commit != INTERIM)
            {
                return Some(format!(
                    "requires {module} at {version}, a commit: pin a release (vX.Y.Z, or -dev.N or -rc.N on a program trunk)"
                ));
            }
        }
    }
    (!own).then(|| format!("does not require its specification, {SPECS}/{suite}"))
}

/// The commit of a replace line's target when the line maps a module of the
/// specifications repository at a version to the same module at a
/// pseudo-version; `None` for any other replace line.
fn replace_to_commit(rest: &str) -> Option<String> {
    let (from, to) = rest.split_once("=>")?;
    let mut from = from.split_whitespace();
    let mut to = to.split_whitespace();
    let (from_module, Some(_), None) = (from.next()?, from.next(), from.next()) else {
        return None;
    };
    let (to_module, to_version, None) = (to.next()?, to.next()?, to.next()) else {
        return None;
    };
    (from_module == to_module && from_module.starts_with(&format!("{SPECS}/")))
        .then(|| pseudo_commit(to_version))
        .flatten()
        .map(str::to_owned)
}

/// The commit a pseudo-version names, `None` when the version is not one.
pub fn pseudo_commit(version: &str) -> Option<&str> {
    is_pseudo(version).then(|| version.rsplit('-').next())?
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

    #[test]
    fn the_smoke_set_is_five_cases_on_x86_64_and_completion_on_aarch64() {
        assert_eq!(smoke_cases("relay-claim", "x86_64").len(), 2);
        assert_eq!(smoke_cases("relay-guest-api", "x86_64").len(), 3);
        assert_eq!(smoke_cases("relay-claim", "aarch64"), Vec::<&str>::new());
        assert_eq!(
            smoke_cases("relay-guest-api", "aarch64"),
            vec![
                "/exit completes the build with its code: the ledger ends and is sent, then the completion, then 200 and ok"
            ]
        );
        assert_eq!(
            smoke_cases("bootstrap-config", "x86_64"),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn an_appliance_targets_architecture_is_its_kernels_directory() {
        let doc: toml::Table = "[qemu]\nkernel = \"../../target/appliance/aarch64/vmlinuz\"\n"
            .parse()
            .unwrap();
        assert_eq!(appliance_arch(&doc).as_deref(), Some("aarch64"));
    }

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
    fn a_pseudo_version_fails_but_of_the_interim_commit() {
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
            let interim = pin.replace("abcdef012345", INTERIM);
            assert_eq!(pin_problem("relay-claim", &interim), None, "{version}");
        }
        let harness = PIN.replace(
            "conformance v0.1.0",
            "conformance v0.0.0-20261201120000-abcdef012345",
        );
        assert!(pin_problem("relay-claim", &harness).is_some());
        let pin = format!(
            "{}\nreplace github.com/buildwarden/buildwarden-specs/conformance v0.3.0-dev.3 => github.com/buildwarden/buildwarden-specs/conformance v0.3.0-dev.2.0.20261201120000-{INTERIM}\n",
            PIN.replace(
                "relay-claim v0.1.0",
                &format!("relay-claim v0.2.0-dev.1.0.20261201120000-{INTERIM}")
            )
        );
        assert_eq!(pin_problem("relay-claim", &pin), None);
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
            "replace github.com/buildwarden/buildwarden-specs/conformance => github.com/buildwarden/buildwarden-specs/conformance v0.1.1-0.20261201120000-abcdef012345\n",
            "replace github.com/buildwarden/buildwarden-specs/conformance v0.3.0 => github.com/buildwarden/buildwarden-specs/conformance v0.2.0\n",
            "replace github.com/buildwarden/buildwarden-specs/conformance v0.3.0 => github.com/example/conformance v0.1.1-0.20261201120000-abcdef012345\n",
            "replace golang.org/x/net v0.57.0 => golang.org/x/net v0.0.0-20261201120000-abcdef012345\n",
        ] {
            let pin = format!("{PIN}\n{replace}");
            let problem = pin_problem("relay-claim", &pin).unwrap();
            assert!(problem.contains("replace"), "{problem}");
        }
    }

    #[test]
    fn this_repository_s_pins_pass() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../conformance");
        for suite in suites(&dir).unwrap() {
            let go_mod = std::fs::read_to_string(dir.join(&suite).join("go.mod")).unwrap();
            assert_eq!(pin_problem(&suite, &go_mod), None, "{suite}");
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
