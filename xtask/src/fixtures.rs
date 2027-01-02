//! `cargo xtask lint-fixtures`: each lint fixture must fail with its own
//! lint, so that a check that stops firing (after a toolchain or tool bump,
//! or a configuration change) is a failure, not a silence.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use toml::{Table, Value};

use crate::Result;
use crate::cmd::Cmd;
use crate::gate::require_deny;
use crate::pins::{self, Pins};
use crate::sources::{self, Code};

/// A case of the lint-fixtures crate: the feature that compiles it in, and
/// the diagnostic code it must fail with.
struct Compiled {
    feature: &'static str,
    code: &'static str,
}

/// Cases clippy must fail on the host toolchain. lint-fixtures has the
/// workspace's lints, as every member does, so these cases test that table.
const CLIPPY: [Compiled; 12] = [
    Compiled {
        feature: "unsafe-code",
        code: "unsafe_code",
    },
    Compiled {
        feature: "fs-read",
        code: "clippy::disallowed_methods",
    },
    Compiled {
        feature: "fs-file",
        code: "clippy::disallowed_types",
    },
    Compiled {
        feature: "path-exists",
        code: "clippy::disallowed_methods",
    },
    Compiled {
        feature: "env-temp-dir",
        code: "clippy::disallowed_methods",
    },
    Compiled {
        feature: "process-command",
        code: "clippy::disallowed_methods",
    },
    Compiled {
        feature: "unwrap",
        code: "clippy::unwrap_used",
    },
    Compiled {
        feature: "expect",
        code: "clippy::expect_used",
    },
    Compiled {
        feature: "panic",
        code: "clippy::panic",
    },
    Compiled {
        feature: "todo",
        code: "clippy::todo",
    },
    Compiled {
        feature: "unimplemented",
        code: "clippy::unimplemented",
    },
    Compiled {
        feature: "dbg",
        code: "clippy::dbg_macro",
    },
];

/// Source-scan cases: the file under lint-fixtures/sources, whether it is
/// whose it is scanned as, and the rule it must be reported for.
const SOURCES: [(&str, Code, &str); 14] = [
    ("tokio_fs.rs", Code::Relay, "tokio::fs"),
    ("cfg_branch.rs", Code::Relay, "std::fs"),
    ("os_fs.rs", Code::Relay, "std::os::*::fs"),
    ("process_alias.rs", Code::Relay, "std::process::Command"),
    ("process_glob.rs", Code::Relay, "std::process::Command"),
    ("in_macro.rs", Code::Relay, "std::fs"),
    ("unsafe_keyword.rs", Code::Relay, sources::UNSAFE),
    ("feature_gate.rs", Code::Init, sources::FEATURE_GATE),
    ("lint_allow.rs", Code::Relay, sources::SUPPRESSION),
    ("lint_expect_cfg_attr.rs", Code::Relay, sources::SUPPRESSION),
    ("clippy_msrv.rs", Code::Relay, sources::SUPPRESSION),
    ("lint_allow_raw.rs", Code::Relay, sources::SUPPRESSION),
    ("lint_allow_macro.rs", Code::Relay, sources::SUPPRESSION),
    ("cfg_not_clippy.rs", Code::Relay, sources::SUPPRESSION),
];

/// Source-scan cases on a tree, scanned as lint-sources scans the root: the
/// directory under lint-fixtures/sources, the one file in it that must be
/// reported, and the rule. In `unsafe-in-relay` a relay file has an `unsafe`
/// block. In `socket-outside-unix` two files open a socket, and only the one
/// outside [`sources::NETWORKING`] is reported. In `init-allow` the
/// appliance's init, which may read files and start a process, does both and
/// suppresses a lint.
const SOURCE_TREES: [(&str, &str, &str); 3] = [
    (
        "unsafe-in-relay",
        "crates/relay/src/main.rs",
        sources::UNSAFE,
    ),
    (
        "socket-outside-unix",
        "crates/relay/src/upstream.rs",
        "tokio::net",
    ),
    (
        "init-allow",
        "appliance/init/src/main.rs",
        sources::SUPPRESSION,
    ),
];

/// cargo-deny cases: the directory under lint-fixtures/deny, and the code it
/// must fail with.
const DENY: [(&str, &str); 7] = [
    ("banned", "banned"),
    ("banned-feature", "banned"),
    ("tokio-feature", "feature-banned"),
    ("duplicate", "duplicate"),
    ("wildcard", "wildcard"),
    ("git-source", "source-not-allowed"),
    ("licence", "rejected"),
];

/// Pin-check cases: the directory under lint-fixtures/pins, the file the
/// check must name, and a part of what it must say.
const PINS: [(&str, &str, &str); 19] = [
    ("toolchain-mismatch", "rust-toolchain.toml", "names channel"),
    (
        "legacy-toolchain",
        "rust-toolchain",
        "in place of rust-toolchain.toml",
    ),
    (
        "member-lints",
        "crates/a/Cargo.toml",
        "`[lints] workspace = true`",
    ),
    (
        "member-publish",
        "crates/a/Cargo.toml",
        "`publish.workspace = true`",
    ),
    (
        "member-outside-crates",
        "Cargo.toml",
        "the member helpers/a",
    ),
    ("implicit-member", "Cargo.lock", "the path package evil"),
    (
        "path-package-named-like-member",
        "Cargo.lock",
        "the path package a 0.1.0",
    ),
    (
        "workspace-lints",
        "Cargo.toml",
        "does not forbid disallowed_methods (at \"allow\"), unwrap_used (missing), panic (at \"deny\")",
    ),
    (
        "workspace-lints",
        "Cargo.toml",
        "[workspace.lints.rust] does not forbid unsafe_code (at \"deny\")",
    ),
    (
        "tooling-dependency",
        "crates/a/Cargo.toml",
        "depends on xtask",
    ),
    (
        "tooling-dependency",
        "crates/a/Cargo.toml",
        "depends on lint-fixtures",
    ),
    (
        "init-dependency",
        "crates/a/Cargo.toml",
        "depends on relay-init",
    ),
    ("build-script", "crates/a/build.rs", "a build script"),
    ("build-script", "crates/b/Cargo.toml", "`package.build`"),
    ("clippy-toml", "crates/a/clippy.toml", "replaces the root"),
    ("clippy-toml", ".clippy.toml", "replaces the root"),
    ("cargo-config", ".cargo/config.toml", "build.rustflags"),
    ("cargo-config", ".cargo/config.toml", "env.CLIPPY_CONF_DIR"),
    ("cargo-config", ".cargo/config.toml", "build.rustc-wrapper"),
];

pub fn run(root: &Path) -> Result {
    let pins = Pins::load(root)?;
    require_deny(root, &pins)?;
    let mut failed = Vec::new();
    let mut count = 0;
    let mut check = |case: String, result: Result| {
        count += 1;
        match result {
            Ok(()) => println!("lint-fixtures: {case}: fails as it must"),
            Err(e) => {
                eprintln!("lint-fixtures: {case}: {e}");
                failed.push(case);
            }
        }
    };

    for (case, cmd, code) in compilations(root) {
        check(case, compiled(cmd, code));
    }
    check("clippy, allow-forbidden".into(), forbidden(root));
    for (file, code, rule) in SOURCES {
        let path = root.join("lint-fixtures/sources").join(file);
        check(format!("lint-sources, {file}"), scanned(&path, code, rule));
    }
    for (dir, file, rule) in SOURCE_TREES {
        let tree = root.join("lint-fixtures/sources").join(dir);
        check(
            format!("lint-sources, {dir}, {file}"),
            scanned_tree(&tree, file, rule),
        );
    }
    for (dir, code) in DENY {
        check(format!("cargo-deny, {dir}"), denied(root, dir, code));
    }
    for (dir, file, says) in PINS {
        check(
            format!("check-pins, {dir}, {file}"),
            pinned(root, dir, file, says),
        );
    }

    if failed.is_empty() {
        println!("lint-fixtures: all {count} cases fail with their own lint");
        Ok(())
    } else {
        Err(format!(
            "{} of {count} cases did not fail as they must: {}; a lint that stopped firing has to be found and restored, not the case removed",
            failed.len(),
            failed.join(", ")
        ))
    }
}

/// The compiler runs of the Rust cases, each with its name and the code it
/// must fail with.
fn compilations(root: &Path) -> Vec<(String, Cmd, &'static str)> {
    let mut runs = Vec::new();
    for case in &CLIPPY {
        let cmd = Cmd::cargo(root)
            .args([
                "clippy",
                "--locked",
                "--package",
                "lint-fixtures",
                "--features",
            ])
            .args([
                case.feature,
                "--message-format=json",
                "--",
                "-D",
                "warnings",
            ]);
        runs.push((format!("clippy, {}", case.feature), cmd, case.code));
    }
    runs
}

/// A compiler run that must fail, with the code among its diagnostics.
fn compiled(cmd: Cmd, code: &str) -> Result {
    let shown = cmd.shown().to_string();
    let output = cmd.output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let found = stdout.contains(&format!("\"code\":{{\"code\":\"{code}\""));
    match (output.status.success(), found) {
        (false, true) => Ok(()),
        (true, _) => Err(format!("`{shown}` passed; it must fail with {code}")),
        (false, false) => Err(format!(
            "`{shown}` failed, but not with {code}:\n{}",
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

/// Clippy on the `allow-forbidden` case, lint-fixtures/forbid, must fail
/// with E0453 for each lint in `pins::FORBIDDEN`. xtask copies the case under
/// target/ and appends the workspace's lints, which the relay inherits, so
/// one of the eight that table leaves at deny, which an `allow` overrides, is
/// found.
fn forbidden(root: &Path) -> Result {
    let work = root.join("target/lint-fixtures/forbid");
    copy_case(&root.join("lint-fixtures/forbid"), &work)?;
    let workspace = pins::read_toml(&root.join("Cargo.toml"))?;
    let lints = workspace
        .get("workspace")
        .and_then(|w| w.get("lints"))
        .and_then(Value::as_table)
        .ok_or("Cargo.toml has no [workspace.lints]")?;
    let manifest = work.join("Cargo.toml");
    let mut text = std::fs::read_to_string(&manifest)
        .map_err(|e| format!("cannot read {}: {e}", manifest.display()))?;
    text.push_str(&lints_text(lints)?);
    std::fs::write(&manifest, text)
        .map_err(|e| format!("cannot write {}: {e}", manifest.display()))?;
    let cmd = Cmd::cargo(&work).args([
        "clippy",
        "--locked",
        "--message-format=json",
        "--",
        "-D",
        "warnings",
    ]);
    let shown = cmd.shown().to_string();
    let output = cmd.output()?;
    if output.status.success() {
        return Err(format!("`{shown}` passed; it must fail with E0453"));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let missing: Vec<&str> = pins::FORBIDDEN
        .into_iter()
        .filter(|lint| !overruled(&stdout, lint))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "`{shown}` in {} did not fail with E0453 for clippy::{}: Cargo.toml's [workspace.lints.clippy] must set each to \"forbid\"",
            work.display(),
            missing.join(", clippy::")
        ))
    }
}

/// A `[lints]` table as manifest text. An entry is a level or `{ level,
/// priority }`, which is all the workspace's table holds; anything else is
/// refused, not dropped.
fn lints_text(lints: &Table) -> Result<String> {
    let mut text = String::new();
    for (tool, entries) in lints {
        let entries = entries
            .as_table()
            .ok_or_else(|| format!("[workspace.lints.{tool}] is not a table"))?;
        writeln!(text, "\n[lints.{tool}]").map_err(|e| e.to_string())?;
        for (lint, entry) in entries {
            let level = |t: &Table| t.get("level").and_then(Value::as_str).map(str::to_string);
            let value = match entry {
                Value::String(level) => Some(format!("{level:?}")),
                Value::Table(t) => match (level(t), t.get("priority")) {
                    (Some(level), None) if t.len() == 1 => Some(format!("{{ level = {level:?} }}")),
                    (Some(level), Some(Value::Integer(priority))) if t.len() == 2 => Some(format!(
                        "{{ level = {level:?}, priority = {priority} }}"
                    )),
                    _ => None,
                },
                _ => None,
            }
            .ok_or_else(|| {
                format!(
                    "[workspace.lints.{tool}] {lint} is neither a level nor {{ level, priority }}, which the allow-forbidden case cannot write out"
                )
            })?;
            writeln!(text, "{lint} = {value}").map_err(|e| e.to_string())?;
        }
    }
    Ok(text)
}

/// Whether compiler messages, one JSON object a line, hold an E0453 for an
/// `allow` of the clippy lint.
fn overruled(messages: &str, lint: &str) -> bool {
    let says = format!("\"message\":\"allow(clippy::{lint}) incompatible with previous forbid\"");
    messages
        .lines()
        .any(|l| l.contains("\"code\":{\"code\":\"E0453\"") && l.contains(&says))
}

fn scanned(path: &Path, code: Code, rule: &str) -> Result {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let findings = sources::scan(&text, code)?;
    if findings.iter().any(|f| f.rule == rule) {
        Ok(())
    } else {
        Err(format!("the scan reported {findings:?}, not {rule}"))
    }
}

/// Of lint-sources' files under the tree, each scanned as whose lint-sources
/// says it is, the one named must be reported, for the rule, and nothing else.
fn scanned_tree(tree: &Path, file: &str, rule: &str) -> Result {
    let mut found = Vec::new();
    for (path, code) in sources::files(tree)? {
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        for finding in sources::scan(&text, code)? {
            found.push((path.clone(), finding.rule));
        }
    }
    if found == [(tree.join(file), rule)] {
        Ok(())
    } else {
        Err(format!(
            "the scan reported {found:?}, not {rule} in {file} alone"
        ))
    }
}

/// cargo-deny, with the repository's deny.toml, on a copy of the fixture
/// under target/, must fail with the code.
fn denied(root: &Path, dir: &str, code: &str) -> Result {
    let work = root.join("target/lint-fixtures/deny").join(dir);
    copy_case(&root.join("lint-fixtures/deny").join(dir), &work)?;
    if dir == "git-source" {
        let dep = work.join("dep");
        for args in [
            &["init", "--quiet"][..],
            &["add", "."],
            &[
                "-c",
                "user.name=lint-fixtures",
                "-c",
                "user.email=lint-fixtures@invalid",
                "commit",
                "--quiet",
                "--no-gpg-sign",
                "-m",
                "fixture",
            ],
        ] {
            Cmd::new("git", &dep).args(args).read()?;
        }
        let manifest = work.join("Cargo.toml");
        let text = std::fs::read_to_string(&manifest)
            .map_err(|e| format!("cannot read {}: {e}", manifest.display()))?;
        let path = dep.display().to_string().replace('\\', "/");
        let url = if path.starts_with('/') {
            format!("file://{path}")
        } else {
            format!("file:///{path}")
        };
        std::fs::write(&manifest, text.replace("GIT_URL", &url))
            .map_err(|e| format!("cannot write {}: {e}", manifest.display()))?;
    }
    let cmd = Cmd::cargo(&work)
        .args(["deny", "--format", "json", "--config"])
        .args([root.join("deny.toml")])
        .args(["check", "bans", "licenses", "sources"]);
    let shown = cmd.shown().to_string();
    let output = cmd.output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let found = stderr.contains(&format!("\"code\":\"{code}\""));
    match (output.status.success(), found) {
        (false, true) => Ok(()),
        (true, _) => Err(format!("`{shown}` passed; it must fail with {code}")),
        (false, false) => Err(format!(
            "`{shown}` failed, but not with {code}:\n{}",
            stderr.trim()
        )),
    }
}

/// A fixture copied to a fresh directory under target/, where what cargo
/// writes stays out of the tree.
fn copy_case(from: &Path, to: &Path) -> Result {
    if to.exists() {
        std::fs::remove_dir_all(to).map_err(|e| format!("cannot clear {}: {e}", to.display()))?;
    }
    copy_dir(from, to)
}

fn copy_dir(from: &Path, to: &Path) -> Result {
    std::fs::create_dir_all(to).map_err(|e| format!("cannot create {}: {e}", to.display()))?;
    let entries =
        std::fs::read_dir(from).map_err(|e| format!("cannot read {}: {e}", from.display()))?;
    for entry in entries.filter_map(std::result::Result::ok) {
        let path: PathBuf = entry.path();
        let target = to.join(entry.file_name());
        if path.is_dir() {
            copy_dir(&path, &target)?;
        } else {
            std::fs::copy(&path, &target)
                .map_err(|e| format!("cannot copy {}: {e}", path.display()))?;
        }
    }
    Ok(())
}

/// The pin check, on the fixture directory, must name the file and say
/// what is wrong with it.
fn pinned(root: &Path, dir: &str, file: &str, says: &str) -> Result {
    let dir = root.join("lint-fixtures/pins").join(dir);
    let pins = Pins::load(&dir)?;
    let problems = pins::problems(&dir, &pins)?;
    if problems
        .iter()
        .any(|p| p.file == file && p.text.contains(says))
    {
        Ok(())
    } else {
        Err(format!(
            "the pin check reported {problems:?}, not a problem in {file} that says {says:?}"
        ))
    }
}
