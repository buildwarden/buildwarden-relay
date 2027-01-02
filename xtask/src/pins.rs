//! `cargo xtask check-pins`: pins.toml is the one place the relay's
//! toolchain and tool versions are named. This holds
//! rust-toolchain.toml and the workflows to it; it checks that the
//! workspace's lints forbid the held clippy lints and unsafe code, that
//! every member sits where lint-sources reads it and has the workspace's
//! lints and no table of its own, that no relay crate has a build script, that
//! every path package in Cargo.lock is such a member and no relay crate
//! depends on a tooling member, and that no toolchain, clippy or cargo
//! configuration replaces the root's. It holds the `[appliance]` and
//! `[firecracker]` tables to their forms. With `--online` it also checks that
//! each file of the source of the appliance's kernel and of its Hyper-V
//! variant's stub is still where its pin says, with its sha256.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use toml::{Table, Value};

use crate::Result;

/// What pins.toml holds.
#[derive(Debug)]
pub struct Pins {
    pub host: String,
    pub tools: BTreeMap<String, String>,
}

/// One way a file disagrees with pins.toml, and how to fix it.
#[derive(Debug, PartialEq, Eq)]
pub struct Problem {
    pub file: String,
    pub text: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.file, self.text)
    }
}

/// The clippy lints the workspace forbids: an `allow` or `expect` of one,
/// however it is written or generated, is error E0453.
pub const FORBIDDEN: [&str; 8] = [
    "disallowed_types",
    "disallowed_methods",
    "unwrap_used",
    "expect_used",
    "panic",
    "todo",
    "unimplemented",
    "dbg_macro",
];

pub fn read_toml(path: &Path) -> Result<Table> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    text.parse::<Table>()
        .map_err(|e| format!("{} does not parse: {e}", path.display()))
}

fn string<'a>(table: &'a Table, key: &str, file: &str) -> Result<&'a str> {
    table
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{file} has no string {key}"))
}

fn table<'a>(table: &'a Table, key: &str, file: &str) -> Result<&'a Table> {
    table
        .get(key)
        .and_then(Value::as_table)
        .ok_or_else(|| format!("{file} has no table [{key}]"))
}

impl Pins {
    pub fn load(root: &Path) -> Result<Pins> {
        let doc = read_toml(&root.join("pins.toml"))?;
        let toolchains = table(&doc, "toolchains", "pins.toml")?;
        let mut tools = BTreeMap::new();
        for (name, version) in table(&doc, "tools", "pins.toml")? {
            let version = version
                .as_str()
                .ok_or_else(|| format!("pins.toml: tools.{name} is not a string"))?;
            tools.insert(name.clone(), version.to_string());
        }
        Ok(Pins {
            host: string(toolchains, "host", "pins.toml [toolchains]")?.to_string(),
            tools,
        })
    }

    pub fn tool(&self, name: &str) -> Result<&str> {
        self.tools
            .get(name)
            .map(String::as_str)
            .ok_or_else(|| format!("pins.toml names no version of {name} under [tools]"))
    }
}

pub fn check(root: &Path, online: bool) -> Result {
    let pins = Pins::load(root)?;
    let mut problems = problems(root, &pins)?;
    problems.extend(crate::parity::pin_problems(root)?);
    if online {
        problems.extend(online_problems(root)?);
    }
    if problems.is_empty() {
        println!(
            "check-pins: rust-toolchain.toml and the workflows agree with pins.toml; the workspace's lints, the members, their lints, their build scripts (none in relay crates), the lock file's path packages, the relay crates' dependencies and the toolchain, clippy and cargo configuration are as docs/invariants.md requires, and the modules of parity/, bench/ and conformance/ledger/ name their pins"
        );
        return Ok(());
    }
    for problem in &problems {
        eprintln!("check-pins: {problem}");
    }
    Err(format!("{} problem(s) (above)", problems.len()))
}

/// Every offline problem under root: a disagreement with pins.toml, or a
/// member, path package or configuration file that escapes the checks.
pub fn problems(root: &Path, pins: &Pins) -> Result<Vec<Problem>> {
    let mut problems = Vec::new();

    let toolchain = read_toml(&root.join("rust-toolchain.toml"))?;
    let channel = toolchain
        .get("toolchain")
        .and_then(Value::as_table)
        .and_then(|t| t.get("channel"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if channel != pins.host {
        problems.push(Problem {
            file: "rust-toolchain.toml".into(),
            text: format!(
                "names channel {channel:?}, and pins.toml's host toolchain is {:?}: make them equal",
                pins.host
            ),
        });
    }
    let doc = read_toml(&root.join("pins.toml"))?;
    if let Err(text) = crate::appliance::pins(&doc) {
        problems.push(Problem {
            file: "pins.toml".into(),
            text: format!(
                "{text}; `cargo xtask appliance update` rewrites the [appliance] tables in this form"
            ),
        });
    }
    if let Err(text) = crate::firecracker::pin(&doc) {
        problems.push(Problem {
            file: "pins.toml".into(),
            text,
        });
    }
    if root.join("rust-toolchain").exists() {
        problems.push(Problem {
            file: "rust-toolchain".into(),
            text: "exists, and rustup reads it in place of rust-toolchain.toml: remove it; the host channel is named in rust-toolchain.toml alone (docs/invariants.md)".into(),
        });
    }

    let workflows = root.join(".github/workflows");
    if workflows.is_dir() {
        let mut entries: Vec<_> = std::fs::read_dir(&workflows)
            .map_err(|e| format!("cannot read {}: {e}", workflows.display()))?
            .filter_map(std::result::Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "yml" || x == "yaml"))
            .collect();
        entries.sort();
        for path in entries {
            let text = std::fs::read_to_string(&path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            let name = format!(
                ".github/workflows/{}",
                path.file_name().unwrap_or_default().to_string_lossy()
            );
            problems.extend(workflow_problems(&name, &text, pins));
        }
    }

    let manifest = read_toml(&root.join("Cargo.toml"))?;
    problems.extend(workspace_lints(&manifest));
    let members = members(root, &manifest, &mut problems)?;
    problems.extend(build_scripts(root, &members));
    problems.extend(lock_packages(root, &members)?);
    problems.extend(clippy_configs(root, &members));
    problems.extend(cargo_config(root)?);
    Ok(problems)
}

/// One workspace member: its directory; its package's name and version,
/// which are what Cargo.lock knows a path package by; and whether its
/// manifest sets `package.build`.
struct Member {
    dir: String,
    name: String,
    version: String,
    build_key: bool,
}

/// Where the appliance's init sits: the one member that is neither relay
/// code nor tooling. It reads files and starts the relay, which relay code
/// may not, so no relay crate depends on it; lint-sources reads its source
/// for everything else (docs/invariants.md, "The appliance's init").
pub const INIT: &str = "appliance/init";

/// Whether a member may sit at dir: relay code under `crates/<name>`, where
/// lint-sources reads it, the appliance's init, or the tooling's own two
/// members.
fn member_dir_allowed(dir: &str) -> bool {
    matches!(dir, "xtask" | "lint-fixtures" | INIT)
        || dir
            .strip_prefix("crates/")
            .is_some_and(|name| !name.is_empty() && !name.contains('/'))
}

/// The level a `[lints]` entry sets: `"deny"`, or `{ level = "deny", ... }`.
fn level(value: &Value) -> Option<&str> {
    match value {
        Value::String(level) => Some(level),
        Value::Table(entry) => entry.get("level").and_then(Value::as_str),
        _ => None,
    }
}

/// Each lint of `FORBIDDEN`, and rustc's `unsafe_code`, is at forbid in
/// Cargo.toml's `[workspace.lints]`: every member inherits that table, and
/// nothing else bans them there.
fn workspace_lints(manifest: &Table) -> Vec<Problem> {
    let lints = manifest
        .get("workspace")
        .and_then(Value::as_table)
        .and_then(|w| w.get("lints"))
        .and_then(Value::as_table);
    let mut problems = Vec::new();
    for (tool, held) in [("rust", &["unsafe_code"][..]), ("clippy", &FORBIDDEN)] {
        let table = lints.and_then(|l| l.get(tool)).and_then(Value::as_table);
        let lowered: Vec<String> = held
            .iter()
            .filter_map(|lint| match table.and_then(|t| t.get(*lint)).map(level) {
                Some(Some("forbid")) => None,
                Some(Some(level)) => Some(format!("{lint} (at {level:?})")),
                Some(None) => Some(format!("{lint} (at no level)")),
                None => Some(format!("{lint} (missing)")),
            })
            .collect();
        if !lowered.is_empty() {
            problems.push(Problem {
                file: "Cargo.toml".into(),
                text: format!(
                    "[workspace.lints.{tool}] does not forbid {}: set each to \"forbid\"; every member inherits this table, and it alone bans these lints (docs/invariants.md, \"No suppression\")",
                    lowered.join(", ")
                ),
            });
        }
    }
    problems
}

/// The members Cargo.toml lists, each checked for where it sits, for
/// `[lints] workspace = true`, which cargo takes with no table beside it, and
/// for `publish.workspace = true`.
fn members(root: &Path, manifest: &Table, problems: &mut Vec<Problem>) -> Result<Vec<Member>> {
    let listed = manifest
        .get("workspace")
        .and_then(Value::as_table)
        .and_then(|w| w.get("members"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let workspace_version = manifest
        .get("workspace")
        .and_then(Value::as_table)
        .and_then(|w| w.get("package"))
        .and_then(Value::as_table)
        .and_then(|p| p.get("version"))
        .and_then(Value::as_str);
    let mut members = Vec::new();
    for dir in listed {
        let Some(dir) = dir.as_str() else {
            continue;
        };
        if !member_dir_allowed(dir) {
            problems.push(Problem {
                file: "Cargo.toml".into(),
                text: format!(
                    "lists the member {dir}: relay code is a crate under crates/<name>/, where lint-sources reads it; move it there"
                ),
            });
        }
        let file = format!("{dir}/Cargo.toml");
        let doc = read_toml(&root.join(&file))?;
        let package = doc.get("package").and_then(Value::as_table);
        let name = string(package.unwrap_or(&Table::new()), "name", &file)?.to_string();
        let lints = doc
            .get("lints")
            .and_then(Value::as_table)
            .cloned()
            .unwrap_or_default();
        if lints.get("workspace").and_then(Value::as_bool) != Some(true) {
            problems.push(Problem {
                file: file.clone(),
                text: "lacks `[lints] workspace = true`: add it, so the workspace's lints apply"
                    .into(),
            });
        }
        let publish = package
            .and_then(|p| p.get("publish"))
            .and_then(Value::as_table)
            .and_then(|p| p.get("workspace"))
            .and_then(Value::as_bool);
        if publish != Some(true) {
            problems.push(Problem {
                file: file.clone(),
                text: "lacks `publish.workspace = true`: add it under [package]".into(),
            });
        }
        let version = match package.and_then(|p| p.get("version")) {
            Some(Value::String(version)) => Some(version.as_str()),
            Some(Value::Table(t)) if t.get("workspace").and_then(Value::as_bool) == Some(true) => {
                workspace_version
            }
            // Cargo's default when a package names none.
            None => Some("0.0.0"),
            Some(_) => None,
        };
        members.push(Member {
            dir: dir.to_string(),
            name,
            version: version
                .ok_or_else(|| format!("{file} has a version check-pins cannot read"))?
                .to_string(),
            build_key: package.is_some_and(|p| p.contains_key("build")),
        });
    }
    Ok(members)
}

/// No relay crate has a build script (Jeff, q3), and nor has the init:
/// neither a `build.rs` beside its Cargo.toml, which cargo runs unless told
/// otherwise, nor a `package.build` key, which names one elsewhere or turns
/// detection on or off. A build script runs code at build time and prints directives to
/// cargo; `cargo::rustc-env=CLIPPY_CONF_DIR=...` alone points clippy, for
/// its crate, at a configuration without the bans. Adding one is a change to
/// the relay's design.
fn build_scripts(root: &Path, members: &[Member]) -> Vec<Problem> {
    let mut problems = Vec::new();
    for member in members
        .iter()
        .filter(|m| m.dir.starts_with("crates/") || m.dir == INIT)
    {
        let script = format!("{}/build.rs", member.dir);
        if root.join(&script).exists() {
            problems.push(Problem {
                file: script,
                text: "is a build script in a relay crate or the init, and cargo runs it: remove it; a build script can change what rustc or clippy enforces for its crate, so adding one is a change to the relay's design (docs/invariants.md)".into(),
            });
        }
        if member.build_key {
            problems.push(Problem {
                file: format!("{}/Cargo.toml", member.dir),
                text: "sets `package.build`: remove it; neither a relay crate nor the init has a build script, and adding one is a change to the relay's design (docs/invariants.md)".into(),
            });
        }
    }
    problems
}

/// Cargo.lock's path packages and what relay crates depend on.
///
/// Every package Cargo.lock has from a path (no `source`) is a member
/// Cargo.toml lists. A path dependency that is not one would be an implicit
/// member, or a crate outside the workspace, that neither the members' checks
/// above nor lint-sources reads. Cargo.lock records a path package by name
/// and version alone, and cargo refuses two path packages that share both
/// ("package collision in the lockfile"), so the pair is its identity: a
/// crate elsewhere that takes a member's name has another version, and is
/// found.
///
/// And no relay crate depends on a member outside `crates/`, xtask,
/// lint-fixtures or the init: none is held to the filesystem and process
/// bans, so code a relay crate linked from one would escape them. Cargo.lock
/// lists each package's dependencies by name, adding the version when the name is not unique and
/// the source when the pair is not: one without a source that names a
/// tooling member's name, and its version if it gives one, is that member.
fn lock_packages(root: &Path, members: &[Member]) -> Result<Vec<Problem>> {
    let lock = root.join("Cargo.lock");
    if !lock.exists() {
        return Ok(vec![Problem {
            file: "Cargo.lock".into(),
            text: "is missing: run `cargo generate-lockfile` and commit it".into(),
        }]);
    }
    let doc = read_toml(&lock)?;
    let mut problems = Vec::new();
    for package in doc
        .get("package")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_table)
    {
        let name = string(package, "name", "Cargo.lock [[package]]")?;
        let version = string(package, "version", "Cargo.lock [[package]]")?;
        if package.get("source").is_some() {
            continue;
        }
        let Some(member) = members
            .iter()
            .find(|m| m.name == name && m.version == version)
        else {
            problems.push(Problem {
                file: "Cargo.lock".into(),
                text: format!(
                    "has the path package {name} {version}, which is not a member Cargo.toml lists: list it as a member under crates/, or remove the path dependency on it"
                ),
            });
            continue;
        };
        if !member.dir.starts_with("crates/") {
            continue;
        }
        for dependency in package
            .get("dependencies")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if let Some(tooling) = tooling_member(dependency, members) {
                problems.push(Problem {
                    file: format!("{}/Cargo.toml", member.dir),
                    text: format!(
                        "depends on {}, the workspace's {} member, which is not relay code: the filesystem and process bans do not hold it; remove the dependency, and put code the relay needs in a crate under crates/ (docs/invariants.md)",
                        tooling.name, tooling.dir
                    ),
                });
            }
        }
    }
    Ok(problems)
}

/// The member outside `crates/` that one entry of a Cargo.lock package's
/// `dependencies` names, if any: `name`, `name version`, or with a source
/// in parentheses after, which no path package has.
fn tooling_member<'a>(dependency: &str, members: &'a [Member]) -> Option<&'a Member> {
    let mut parts = dependency.split_whitespace();
    let (Some(name), version, None) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    members.iter().find(|m| {
        !m.dir.starts_with("crates/") && m.name == name && version.is_none_or(|v| v == m.version)
    })
}

/// Clippy reads the first `.clippy.toml` or `clippy.toml` it finds from a
/// member's directory up, so one nearer a member than the root's replaces it
/// for that member, bans and all. Only the root's, xtask's and the init's
/// may exist, and no `.clippy.toml`, which clippy reads first.
fn clippy_configs(root: &Path, members: &[Member]) -> Vec<Problem> {
    let mut dirs = std::collections::BTreeSet::from([String::new()]);
    for member in members {
        let mut dir = member.dir.as_str();
        loop {
            dirs.insert(dir.to_string());
            match dir.rsplit_once('/') {
                Some((parent, _)) => dir = parent,
                None => break,
            }
        }
    }
    let admitted = [
        "clippy.toml",
        "xtask/clippy.toml",
        &format!("{INIT}/clippy.toml"),
    ];
    let mut problems = Vec::new();
    for dir in dirs {
        for name in [".clippy.toml", "clippy.toml"] {
            let file = if dir.is_empty() {
                name.to_string()
            } else {
                format!("{dir}/{name}")
            };
            if root.join(&file).exists() && !admitted.contains(&&file[..]) {
                problems.push(Problem {
                    file,
                    text: "replaces the root clippy.toml, and its bans, for the members under it: remove it; an exception is a change to the relay's design (docs/invariants.md)".into(),
                });
            }
        }
    }
    problems
}

/// The whole of `.cargo/config.toml`: the alias that runs xtask. Any other
/// key (rustflags, `[env]`, a `rustc-wrapper`, another rustc, an `include`)
/// can change what rustc or clippy enforces for some code, so the file is
/// held to exactly this, and the legacy `.cargo/config` may not exist.
const CARGO_CONFIG: &str = r#"
[alias]
xtask = "run --locked --quiet --package xtask --"
"#;

fn cargo_config(root: &Path) -> Result<Vec<Problem>> {
    let mut problems = Vec::new();
    let allowed = CARGO_CONFIG
        .parse::<Table>()
        .map_err(|e| format!("xtask's CARGO_CONFIG does not parse: {e}"))?;
    if root.join(".cargo/config").exists() {
        problems.push(Problem {
            file: ".cargo/config".into(),
            text: "exists, and cargo reads it: remove it; .cargo/config.toml holds the xtask alias alone (docs/invariants.md)".into(),
        });
    }
    let path = root.join(".cargo/config.toml");
    if path.exists() {
        let doc = read_toml(&path)?;
        let mut keys = Vec::new();
        extra_keys(&doc, &allowed, "", &mut keys);
        for key in keys {
            problems.push(Problem {
                file: ".cargo/config.toml".into(),
                text: format!(
                    "sets {key}: it may hold only `[alias] xtask = \"run --locked --quiet --package xtask --\"`, since any other key can change what rustc or clippy enforces; remove it, as an exception is a change to the relay's design (docs/invariants.md)"
                ),
            });
        }
    }
    Ok(problems)
}

/// Each key of a configuration table, by its dotted path down to the values,
/// that the allowed table does not hold with the same value.
fn extra_keys(table: &Table, allowed: &Table, prefix: &str, out: &mut Vec<String>) {
    for (key, value) in table {
        let path = format!("{prefix}{key}");
        match (value, allowed.get(key)) {
            (Value::Table(inner), Some(Value::Table(want))) => {
                extra_keys(inner, want, &format!("{path}."), out);
            }
            (Value::Table(inner), _) => extra_keys(inner, &Table::new(), &format!("{path}."), out),
            (_, Some(want)) if want == value => {}
            _ => out.push(path),
        }
    }
}

/// The flags of `cargo install` that take a value.
const INSTALL_VALUE_FLAGS: [&str; 16] = [
    "--version",
    "--root",
    "--git",
    "--branch",
    "--tag",
    "--rev",
    "--path",
    "--registry",
    "--index",
    "--target",
    "--target-dir",
    "--features",
    "-F",
    "--profile",
    "--jobs",
    "-j",
];

/// What in one workflow names a toolchain or a tool version that pins.toml
/// does not: a nightly by date, another channel given to rustup or cargo, or a
/// `cargo install` of a tool at another version or at none.
pub fn workflow_problems(file: &str, text: &str, pins: &Pins) -> Vec<Problem> {
    let mut problems = Vec::new();
    let mut bad = |line: usize, text: String| {
        problems.push(Problem {
            file: format!("{file}:{line}"),
            text,
        });
    };
    for (n, line) in text.lines().enumerate() {
        let n = n + 1;
        let code = line.split(" #").next().unwrap_or_default();
        let words: Vec<&str> = code
            .split_whitespace()
            .map(|w| w.trim_matches(|c| c == '"' || c == '\'' || c == ',' || c == ';'))
            .collect();

        // Any nightly named by date.
        for word in &words {
            if let Some(at) = word.find("nightly-") {
                let nightly: String = word[at..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                    .collect();
                if nightly.len() >= "nightly-0000-00-00".len() {
                    bad(
                        n,
                        format!(
                            "names {nightly}, and pins.toml names one toolchain, {:?}: use it",
                            pins.host
                        ),
                    );
                }
            }
        }

        let mut channels = Vec::new();
        for (i, word) in words.iter().enumerate() {
            let next = words.get(i + 1).copied().unwrap_or_default();
            if let Some(channel) = word.strip_prefix('+')
                && i > 0
                && matches!(words[i - 1], "cargo" | "rustc" | "rustup" | "rustdoc")
            {
                channels.push(channel.to_string());
            }
            if *word == "--toolchain" || word.ends_with("RUSTUP_TOOLCHAIN:") {
                channels.push(next.to_string());
            }
            if let Some(value) = word.strip_prefix("RUSTUP_TOOLCHAIN=") {
                channels.push(value.to_string());
            }
            if *word == "rustup" {
                let rest = &words[i + 1..];
                let after = match rest {
                    ["toolchain", "install", after @ ..] | ["install", after @ ..] => after
                        .iter()
                        .take_while(|w| !w.starts_with('-') && !is_shell(w))
                        .collect(),
                    ["run" | "default", channel, ..] | ["override", "set", channel, ..] => {
                        vec![channel]
                    }
                    _ => Vec::new(),
                };
                channels.extend(after.into_iter().map(|c| (*c).to_string()));
            }
            if *word == "cargo" && next == "install" {
                for (tool, version) in installs(&words[i + 2..]) {
                    match (pins.tools.get(&tool), version) {
                        (Some(want), Some(got)) if *want == got => {}
                        (Some(want), got) => bad(
                            n,
                            format!(
                                "installs {tool} at {}, and pins.toml names {want}: install {tool}@{want}",
                                got.as_deref().unwrap_or("no version")
                            ),
                        ),
                        (None, _) => bad(
                            n,
                            format!(
                                "installs {tool}, which pins.toml does not name: add it under [tools] and install it at that version"
                            ),
                        ),
                    }
                }
            }
        }
        for channel in channels {
            if channel != pins.host {
                bad(
                    n,
                    format!(
                        "names the toolchain {channel:?}, and pins.toml names {:?}: use it",
                        pins.host
                    ),
                );
            }
        }
    }
    problems
}

fn is_shell(word: &str) -> bool {
    matches!(word, "&&" | "||" | "|" | ";" | "\\")
}

/// The tools a `cargo install` command line installs, each with the version
/// it names, from the words after `install`.
fn installs(words: &[&str]) -> Vec<(String, Option<String>)> {
    let mut tools = Vec::new();
    let mut version = None;
    let mut i = 0;
    while i < words.len() && !is_shell(words[i]) {
        let word = words[i];
        if word == "--version" {
            version = words.get(i + 1).map(|v| (*v).to_string());
        }
        if INSTALL_VALUE_FLAGS.contains(&word) {
            i += 2;
            continue;
        }
        if !word.starts_with('-') {
            match word.split_once('@') {
                Some((tool, v)) => tools.push((tool.to_string(), Some(v.to_string()))),
                None => tools.push((word.to_string(), None)),
            }
        }
        i += 1;
    }
    for tool in &mut tools {
        if tool.1.is_none() {
            tool.1.clone_from(&version);
        }
    }
    tools
}

/// Each file of the source of the appliance's kernel and of its Hyper-V
/// variant's stub is still where its pin says, with its sha256.
fn online_problems(root: &Path) -> Result<Vec<Problem>> {
    let mut problems = Vec::new();
    // The build fetches none of these, and a release's notes link them.
    let cache = root.join("target/appliance/cache");
    std::fs::create_dir_all(&cache)
        .map_err(|e| format!("cannot create {}: {e}", cache.display()))?;
    for arch in crate::appliance::pins(&read_toml(&root.join("pins.toml"))?)? {
        let stub = arch.efistub_source.iter().map(|file| ("stub", file));
        for (what, file) in arch.source.iter().map(|f| ("kernel", f)).chain(stub) {
            if let Err(text) = crate::appliance::fetch(&cache, file) {
                problems.push(Problem {
                    file: format!("pins.toml [appliance.{}]", arch.name),
                    text: format!("a file of the {what}'s source: {text}"),
                });
            }
        }
    }
    Ok(problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    // `--online` reads every file of the kernel's source, on each
    // architecture, and of the stub's, on the one that has it, and names each
    // one that is not what its pin says. The files are put in the cache first, with other contents, so that nothing
    // is downloaded; aarch64's pins are given sums of their own, since a file
    // with a wrong sum is removed and the next pin of it would be fetched.
    #[test]
    fn a_changed_file_of_a_pinned_source_is_an_online_problem() {
        let repository = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let text = std::fs::read_to_string(repository.join("pins.toml")).unwrap();
        let (before, aarch64) = text.split_once("[appliance.aarch64]").unwrap();
        let mut aarch64 = aarch64.to_string();
        for arch in crate::appliance::pins(&text.parse().unwrap()).unwrap() {
            for file in &arch.source {
                let reversed: String = file.sha256.chars().rev().collect();
                aarch64 = aarch64.replace(&file.sha256, &reversed);
            }
        }
        let text = format!("{before}[appliance.aarch64]{aarch64}");

        let root = std::env::temp_dir().join(format!("xtask-pins-online-{}", std::process::id()));
        let cache = root.join("target/appliance/cache");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(root.join("pins.toml"), &text).unwrap();
        let mut want = Vec::new();
        for arch in crate::appliance::pins(&text.parse().unwrap()).unwrap() {
            let stub = arch.efistub_source.iter().map(|f| ("stub", f));
            for (what, file) in arch.source.iter().map(|f| ("kernel", f)).chain(stub) {
                let name = file.url.rsplit('/').next().unwrap();
                let cached = cache.join(format!("{}-{name}", &file.sha256[..16]));
                std::fs::write(cached, "another file").unwrap();
                want.push((arch.name.clone(), what, file.clone()));
            }
        }
        let problems = online_problems(&root).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert!(want.iter().any(|(_, what, _)| *what == "stub"), "{want:?}");
        for (arch, what, file) in want {
            assert!(
                problems.iter().any(|p| {
                    p.file == format!("pins.toml [appliance.{arch}]")
                        && p.text.starts_with(&format!(
                            "a file of the {what}'s source: {} has",
                            file.url
                        ))
                        && p.text.contains(&file.sha256)
                }),
                "{arch}, {}: {problems:?}",
                file.url
            );
        }
    }

    fn pins() -> Pins {
        Pins {
            host: "1.100.1".into(),
            tools: BTreeMap::from([("cargo-deny".into(), "0.22.3".into())]),
        }
    }

    fn texts(workflow: &str) -> Vec<String> {
        workflow_problems("ci.yml", workflow, &pins())
            .into_iter()
            .map(|p| p.text)
            .collect()
    }

    #[test]
    fn a_workflow_on_the_pins_passes() {
        let workflow = "
      - run: rustup toolchain install
      - run: rustup toolchain install 1.100.1 --profile minimal --component clippy
      - run: cargo install --locked cargo-deny@0.22.3
      - run: cargo +1.100.1 build
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
";
        assert_eq!(texts(workflow), Vec::<String>::new());
    }

    #[test]
    fn a_nightly_fails() {
        let found = texts("      - run: rustup toolchain install nightly-2026-11-04");
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].contains("nightly-2026-11-04"));
    }

    #[test]
    fn another_channel_fails() {
        for line in [
            "run: rustup toolchain install stable",
            "run: cargo +beta test",
            "run: rustup run 1.99.0 cargo test",
            "RUSTUP_TOOLCHAIN: stable",
            "run: rustup component add clippy --toolchain stable",
        ] {
            let found = texts(line);
            assert_eq!(found.len(), 1, "{line}: {found:?}");
            assert!(
                found[0].contains("names the toolchain"),
                "{line}: {found:?}"
            );
        }
    }

    #[test]
    fn a_tool_at_another_version_or_none_fails() {
        assert!(texts("run: cargo install --locked cargo-deny@0.22.2")[0].contains("at 0.22.2"));
        assert!(texts("run: cargo install --locked cargo-deny")[0].contains("at no version"));
        assert!(texts("run: cargo install cargo-vet@1.0.0")[0].contains("does not name"));
        assert_eq!(
            texts("run: cargo install --locked --version 0.22.3 cargo-deny"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn cargo_config_holds_the_alias_alone() {
        let allowed: Table = CARGO_CONFIG.parse().unwrap();
        let extra = |text: &str| {
            let mut keys = Vec::new();
            extra_keys(&text.parse().unwrap(), &allowed, "", &mut keys);
            keys
        };
        assert_eq!(extra(CARGO_CONFIG), Vec::<String>::new());
        assert_eq!(
            extra(
                "[alias]\nxtask = \"run --package xtask --\"\nclippy = \"check\"\n[build]\nrustc-wrapper = \"w\"\n[target.x86_64-unknown-linux-gnu]\nrustflags = [\"-A\", \"warnings\"]\n"
            ),
            vec![
                "alias.clippy",
                "alias.xtask",
                "build.rustc-wrapper",
                "target.x86_64-unknown-linux-gnu.rustflags",
            ]
        );
    }

    #[test]
    fn a_dependency_on_a_tooling_member() {
        let member = |dir: &str, name: &str| Member {
            dir: dir.into(),
            name: name.into(),
            version: "0.0.0".into(),
            build_key: false,
        };
        let members = [
            member("crates/relay", "relay"),
            member("xtask", "xtask"),
            member("lint-fixtures", "lint-fixtures"),
        ];
        let found = |dependency: &str| tooling_member(dependency, &members).map(|m| &*m.dir);
        assert_eq!(found("xtask"), Some("xtask"));
        assert_eq!(found("lint-fixtures 0.0.0"), Some("lint-fixtures"));
        assert_eq!(found("xtask 0.1.0"), None);
        assert_eq!(
            found("xtask 0.0.0 (registry+https://github.com/rust-lang/crates.io-index)"),
            None
        );
        assert_eq!(found("relay"), None);
        assert_eq!(found("toml"), None);
    }

    #[test]
    fn the_workspace_forbids_the_held_lints() {
        let with = |unsafe_code: &str, clippy: &str| {
            format!(
                "[workspace.lints.rust]\nunsafe_code = \"{unsafe_code}\"\n[workspace.lints.clippy]\n{clippy}"
            )
            .parse::<Table>()
            .unwrap()
        };
        let texts =
            |m: &Table| -> Vec<String> { workspace_lints(m).into_iter().map(|p| p.text).collect() };
        let all: Vec<String> = FORBIDDEN
            .iter()
            .map(|l| format!("{l} = \"forbid\""))
            .collect();
        let all = all.join("\n");
        assert_eq!(texts(&with("forbid", &all)), Vec::<String>::new());
        let written = all.replace(
            "unwrap_used = \"forbid\"",
            "unwrap_used = { level = \"forbid\", priority = 1 }",
        );
        assert_eq!(texts(&with("forbid", &written)), Vec::<String>::new());
        // At deny an `allow` overrides a lint, so deny is too low.
        let lowered = all
            .replace("unwrap_used = \"forbid\"\n", "")
            .replace("panic = \"forbid\"", "panic = { level = \"deny\" }");
        let found = texts(&with("forbid", &lowered));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("does not forbid unwrap_used (missing), panic (at \"deny\")"),
            "{found:?}"
        );
        let found = texts(&with("deny", &all));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("does not forbid unsafe_code (at \"deny\")"));
        let none = texts(&Table::new());
        assert_eq!(none.len(), 2, "{none:?}");
        assert!(none[0].contains("does not forbid unsafe_code (missing)"));
    }
}
