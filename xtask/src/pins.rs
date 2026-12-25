//! `cargo xtask check-pins`: pins.toml is the one place the relay's
//! toolchains, forks and tool versions are named. This holds
//! rust-toolchain.toml and the workflows to it; it checks that the
//! workspace's lints deny the held clippy lints and forbid unsafe code, that
//! every member sits where lint-sources reads it and has the workspace's
//! lints (relay-core, found by its package name, with the held clippy lints
//! and `unsafe_code` at forbid; relay-native and relay-hermit with
//! `unsafe_code` at deny),
//! that no relay crate has a build script, that
//! every path package in Cargo.lock is such a member and no relay crate
//! depends on a tooling member, and that no toolchain, clippy or cargo
//! configuration replaces the root's. It holds the `[appliance]` and
//! `[firecracker]` tables to their forms. With `--online` it also checks each
//! fork's tag still names its commit, that the carried hermit-rs pins the
//! Hermit channel, and that each file of the source of the appliance's
//! kernel and stub is still where its pin says, with its sha256.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use toml::{Table, Value};

use crate::Result;
use crate::cmd::Cmd;

/// What pins.toml holds.
#[derive(Debug)]
pub struct Pins {
    pub host: String,
    pub hermit: String,
    /// The nightly the carried hermit-loader is built with.
    pub hermit_loader: String,
    pub forks: Vec<Fork>,
    pub tools: BTreeMap<String, String>,
}

/// One carried fork of Hermit.
#[derive(Debug)]
pub struct Fork {
    pub name: String,
    pub repository: String,
    pub tag: String,
    pub commit: String,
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

/// The clippy lints the workspace denies and relay-core forbids (Jeff, q4):
/// in relay-core an `allow` or `expect` of one, however it is written or
/// generated, is error E0453. The entry crates hold them at deny, where the
/// source scan fails on their `allow` and `expect`, so that a dependency's
/// derive or attribute macro that allows one in its own expansion compiles.
pub const FORBIDDEN: [&str; 9] = [
    "incompatible_msrv",
    "disallowed_types",
    "disallowed_methods",
    "unwrap_used",
    "expect_used",
    "panic",
    "todo",
    "unimplemented",
    "dbg_macro",
];

/// The package whose `[lints]` table is the workspace's with `FORBIDDEN` at
/// forbid, found by its name wherever it sits. Cargo cannot raise a
/// workspace lint for one member, so it writes the table out, and the check
/// holds it to `core_lints`.
pub const CORE: &str = "relay-core";

/// The packages with one `unsafe` site each, and what it is: relay-native
/// adopts host mode's frame socket (Jeff, m3-relay-host-mode q3), and
/// relay-hermit opens the build link's packet socket (Jeff,
/// m3-relay-unikernel q1). The `[lints]` table of each is the workspace's
/// with `unsafe_code` at deny, so that its one site can allow it, and `cargo
/// xtask lint-sources` holds every other `unsafe` and `allow(unsafe_code)`
/// out.
pub const UNSAFE_SITES: [(&str, &str); 2] = [
    ("relay-native", "the frame socket's adoption"),
    ("relay-hermit", "the packet socket's opening"),
];

/// The rustc lint every member holds at forbid, but those of `UNSAFE_SITES`
/// at deny.
const UNSAFE: &str = "unsafe_code";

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
        let mut forks = Vec::new();
        if let Some(entries) = doc.get("forks").and_then(Value::as_table) {
            for (name, fork) in entries {
                let fork = fork
                    .as_table()
                    .ok_or_else(|| format!("pins.toml: forks.{name} is not a table"))?;
                let file = format!("pins.toml [forks.{name}]");
                forks.push(Fork {
                    name: name.clone(),
                    repository: string(fork, "repository", &file)?.to_string(),
                    tag: string(fork, "tag", &file)?.to_string(),
                    commit: string(fork, "commit", &file)?.to_string(),
                });
            }
        }
        let mut tools = BTreeMap::new();
        for (name, version) in table(&doc, "tools", "pins.toml")? {
            let version = version
                .as_str()
                .ok_or_else(|| format!("pins.toml: tools.{name} is not a string"))?;
            tools.insert(name.clone(), version.to_string());
        }
        Ok(Pins {
            host: string(toolchains, "host", "pins.toml [toolchains]")?.to_string(),
            hermit: string(toolchains, "hermit", "pins.toml [toolchains]")?.to_string(),
            hermit_loader: string(toolchains, "hermit-loader", "pins.toml [toolchains]")?
                .to_string(),
            forks,
            tools,
        })
    }

    pub fn tool(&self, name: &str) -> Result<&str> {
        self.tools
            .get(name)
            .map(String::as_str)
            .ok_or_else(|| format!("pins.toml names no version of {name} under [tools]"))
    }

    /// The carried fork `name`.
    pub fn fork(&self, name: &str) -> Result<&Fork> {
        self.forks
            .iter()
            .find(|f| f.name == name)
            .ok_or_else(|| format!("pins.toml has no [forks.{name}]"))
    }

    fn is_channel(&self, channel: &str) -> bool {
        [&self.host, &self.hermit, &self.hermit_loader]
            .into_iter()
            .any(|c| c == channel)
    }
}

pub fn check(root: &Path, online: bool) -> Result {
    let pins = Pins::load(root)?;
    let mut problems = problems(root, &pins)?;
    problems.extend(crate::parity::pin_problems(root)?);
    if online {
        problems.extend(online_problems(root, &pins)?);
    }
    if problems.is_empty() {
        println!(
            "check-pins: rust-toolchain.toml and the workflows agree with pins.toml; the workspace's lints, the members, their lints, their build scripts (none in relay crates), the lock file's path packages, the relay crates' dependencies and the toolchain, clippy and cargo configuration are as docs/invariants.md requires, and the modules of parity/ and bench/ name their pins"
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

/// Each lint of `FORBIDDEN` is at deny, or forbid, in Cargo.toml's
/// `[workspace.lints.clippy]`: that table is the only one that bans them in
/// the members that inherit it (xtask and lint-fixtures; relay-native and
/// relay-hermit write it out), and
/// `core_lints` raises them to forbid whatever the table says. And
/// `unsafe_code` is at forbid in `[workspace.lints.rust]`, for every member.
fn workspace_lints(manifest: &Table) -> Vec<Problem> {
    let lints = manifest
        .get("workspace")
        .and_then(Value::as_table)
        .and_then(|w| w.get("lints"))
        .and_then(Value::as_table);
    let tool = |name: &str| lints.and_then(|l| l.get(name)).and_then(Value::as_table);
    let at = |table: Option<&Table>, lint: &str| match table.and_then(|t| t.get(lint)).map(level) {
        Some(Some(level)) => format!("at {level:?}"),
        Some(None) => "at no level".to_string(),
        None => "missing".to_string(),
    };
    let clippy = tool("clippy");
    let lowered: Vec<String> = FORBIDDEN
        .into_iter()
        .filter(|lint| {
            !matches!(
                clippy.and_then(|c| c.get(*lint)).map(level),
                Some(Some("deny" | "forbid"))
            )
        })
        .map(|lint| format!("{lint} ({})", at(clippy, lint)))
        .collect();
    let mut problems = Vec::new();
    if !lowered.is_empty() {
        problems.push(Problem {
            file: "Cargo.toml".into(),
            text: format!(
                "[workspace.lints.clippy] does not deny {}: set each to \"deny\"; the entry crates and xtask have this table, and it alone bans these lints there (docs/invariants.md, \"No suppression\")",
                lowered.join(", ")
            ),
        });
    }
    let rust = tool("rust");
    if rust.and_then(|r| r.get(UNSAFE)).map(level) != Some(Some("forbid")) {
        problems.push(Problem {
            file: "Cargo.toml".into(),
            text: format!(
                "[workspace.lints.rust] does not forbid {UNSAFE} ({}): set it to \"forbid\"; xtask and lint-fixtures inherit this table, and check-pins holds relay-core's at forbid too and relay-native's and relay-hermit's at deny (docs/invariants.md, \"No `unsafe`\")",
                at(rust, UNSAFE)
            ),
        });
    }
    problems
}

/// The `[lints]` table `CORE` must have: the workspace's, with each lint of
/// `FORBIDDEN` and `unsafe_code` at forbid.
pub fn core_lints(manifest: &Table) -> Table {
    let mut lints = manifest
        .get("workspace")
        .and_then(Value::as_table)
        .and_then(|w| w.get("lints"))
        .and_then(Value::as_table)
        .cloned()
        .unwrap_or_default();
    let clippy = lints
        .entry("clippy")
        .or_insert_with(|| Value::Table(Table::new()));
    if !clippy.is_table() {
        *clippy = Value::Table(Table::new());
    }
    if let Value::Table(clippy) = clippy {
        for lint in FORBIDDEN {
            clippy.insert(lint.to_string(), Value::String("forbid".into()));
        }
    }
    let rust = lints
        .entry("rust")
        .or_insert_with(|| Value::Table(Table::new()));
    if !rust.is_table() {
        *rust = Value::Table(Table::new());
    }
    if let Value::Table(rust) = rust {
        rust.insert(UNSAFE.to_string(), Value::String("forbid".into()));
    }
    lints
}

/// The `[lints]` table each member of `UNSAFE_SITES` must have: the
/// workspace's, with `unsafe_code` at deny.
pub fn unsafe_site_lints(manifest: &Table) -> Table {
    let mut lints = manifest
        .get("workspace")
        .and_then(Value::as_table)
        .and_then(|w| w.get("lints"))
        .and_then(Value::as_table)
        .cloned()
        .unwrap_or_default();
    let rust = lints
        .entry("rust")
        .or_insert_with(|| Value::Table(Table::new()));
    if !rust.is_table() {
        *rust = Value::Table(Table::new());
    }
    if let Value::Table(rust) = rust {
        rust.insert(UNSAFE.to_string(), Value::String("deny".into()));
    }
    lints
}

/// The problem with a member's lints: `CORE`'s must be `forbidding`,
/// those of `UNSAFE_SITES` `allowing`, and every other member's the
/// workspace's.
fn member_lints(
    name: &str,
    file: &str,
    lints: &Table,
    forbidding: &Table,
    allowing: &Table,
) -> Option<Problem> {
    let site = UNSAFE_SITES.iter().find(|(n, _)| *n == name);
    let text = match (name, site) {
        (CORE, _) => format!(
            "is {CORE}'s, and has a `[lints]` table that differs from the workspace's with {UNSAFE} and clippy's {} at forbid, at {}: write Cargo.toml's [workspace.lints] out here with those set to \"forbid\" (cargo cannot raise a workspace lint for one member); docs/invariants.md, \"No suppression\"",
            FORBIDDEN.join(", "),
            differs(lints, forbidding)?,
        ),
        (_, Some((_, site))) => format!(
            "is {name}'s, and has a `[lints]` table that differs from the workspace's with {UNSAFE} at deny, at {}: write Cargo.toml's [workspace.lints] out here with {UNSAFE} set to \"deny\", the one change that lets {site} allow it; docs/invariants.md, \"No `unsafe`\"",
            differs(lints, allowing)?,
        ),
        _ if lints.get("workspace").and_then(Value::as_bool) != Some(true) => {
            "lacks `[lints] workspace = true`: add it, so the workspace's lints apply".into()
        }
        _ => return None,
    };
    Some(Problem {
        file: file.to_string(),
        text,
    })
}

/// Where a written-out `[lints]` table differs from the one it must be,
/// joined for a problem's text; `None` when it does not.
fn differs(lints: &Table, want: &Table) -> Option<String> {
    let mut differ = Vec::new();
    extra_keys(lints, want, "", &mut differ);
    extra_keys(want, lints, "", &mut differ);
    differ.sort();
    differ.dedup();
    (!differ.is_empty()).then(|| differ.join(", "))
}

/// The members Cargo.toml lists, each checked for where it sits, for its
/// lints (`[lints] workspace = true`, or for `CORE`, which must be among
/// them, `core_lints`) and for `publish.workspace = true`.
fn members(root: &Path, manifest: &Table, problems: &mut Vec<Problem>) -> Result<Vec<Member>> {
    let forbidding = core_lints(manifest);
    let allowing = unsafe_site_lints(manifest);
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
        problems.extend(member_lints(&name, &file, &lints, &forbidding, &allowing));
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
    if !members.iter().any(|m| m.name == CORE) {
        problems.push(Problem {
            file: "Cargo.toml".into(),
            text: format!(
                "lists no member named {CORE}, the crate whose lints are held at forbid: renaming it is a change to the relay's design (docs/invariants.md, \"No suppression\")"
            ),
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
/// does not: a nightly by date, a channel given to rustup or cargo, or a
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
                if nightly.len() >= "nightly-0000-00-00".len() && !pins.is_channel(&nightly[..18]) {
                    bad(
                        n,
                        format!(
                            "names {nightly}, and pins.toml's nightlies are {} (Hermit) and {} (Hermit's loader): name one of those, or move pins.toml",
                            pins.hermit, pins.hermit_loader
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
            if !pins.is_channel(&channel) {
                bad(
                    n,
                    format!(
                        "names the toolchain {channel:?}, and pins.toml names {:?} (host), {:?} (Hermit) and {:?} (Hermit's loader): use one of them",
                        pins.host, pins.hermit, pins.hermit_loader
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

/// Each fork's tag still names its commit, and hermit-rs at that commit pins
/// the Hermit channel.
fn online_problems(root: &Path, pins: &Pins) -> Result<Vec<Problem>> {
    let mut problems = Vec::new();
    for fork in &pins.forks {
        let tag = format!("refs/tags/{}", fork.tag);
        let listing = Cmd::new("git", root)
            .args(["ls-remote", &fork.repository, &tag, &format!("{tag}^{{}}")])
            .read()?;
        let commit = tag_commit(&listing, &tag);
        if commit.as_deref() != Some(fork.commit.as_str()) {
            problems.push(Problem {
                file: format!("pins.toml [forks.{}]", fork.name),
                text: format!(
                    "tag {} of {} names {}, not {}: find out why the tag moved before changing the pin",
                    fork.tag,
                    fork.repository,
                    commit.as_deref().unwrap_or("nothing"),
                    fork.commit
                ),
            });
        }
    }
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
    let hermit_rs = pins.fork("hermit-rs")?;
    let path = hermit_rs
        .repository
        .strip_prefix("https://github.com/")
        .ok_or("pins.toml: forks.hermit-rs.repository is not a https://github.com/ URL")?;
    let url = format!(
        "https://raw.githubusercontent.com/{path}/{}/rust-toolchain.toml",
        hermit_rs.commit
    );
    let text = Cmd::new("curl", root).args(["-fsSL", &url]).read()?;
    let channel = text
        .parse::<Table>()
        .ok()
        .and_then(|t| {
            t.get("toolchain")
                .and_then(Value::as_table)
                .and_then(|t| t.get("channel"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    if channel != pins.hermit {
        problems.push(Problem {
            file: "pins.toml [toolchains]".into(),
            text: format!(
                "hermit is {}, and hermit-rs at {} pins {channel:?}: make them equal, and move the workspace's rust-version with it",
                pins.hermit, hermit_rs.commit
            ),
        });
    }
    Ok(problems)
}

/// The commit a `git ls-remote` listing gives a tag: the peeled line of an
/// annotated tag, else the tag's own.
fn tag_commit(listing: &str, tag: &str) -> Option<String> {
    let mut direct = None;
    for line in listing.lines() {
        let mut parts = line.split_whitespace();
        let (Some(sha), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        if name == format!("{tag}^{{}}") {
            return Some(sha.to_string());
        }
        if name == tag {
            direct = Some(sha.to_string());
        }
    }
    direct
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pins() -> Pins {
        Pins {
            host: "1.100.1".into(),
            hermit: "nightly-2026-02-01".into(),
            hermit_loader: "nightly-2026-08-15".into(),
            forks: Vec::new(),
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
      - run: rustup toolchain install nightly-2026-02-01 --profile minimal --component rust-src
      - run: rustup toolchain install nightly-2026-08-15 --profile minimal --component llvm-tools
      - run: cargo install --locked cargo-deny@0.22.3
      - run: cargo +nightly-2026-02-01 build
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
";
        assert_eq!(texts(workflow), Vec::<String>::new());
    }

    #[test]
    fn another_nightly_fails() {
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
            member("crates/relay-core", "relay-core"),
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
        assert_eq!(found("relay-core"), None);
        assert_eq!(found("toml"), None);
    }

    #[test]
    fn the_workspace_denies_the_held_lints() {
        let with = |unsafe_code: &str, clippy: &str| {
            format!(
                "[workspace.lints.rust]\nunsafe_code = \"{unsafe_code}\"\n[workspace.lints.clippy]\n{clippy}"
            )
            .parse::<Table>()
            .unwrap()
        };
        let manifest = |clippy: &str| with("forbid", clippy);
        let all: Vec<String> = FORBIDDEN
            .iter()
            .map(|l| format!("{l} = \"deny\""))
            .collect();
        assert_eq!(workspace_lints(&manifest(&all.join("\n"))), Vec::new());
        let forbid = all.join("\n").replace(
            "unwrap_used = \"deny\"",
            "unwrap_used = { level = \"forbid\", priority = 1 }",
        );
        assert_eq!(workspace_lints(&manifest(&forbid)), Vec::new());
        let lowered = all
            .join("\n")
            .replace("unwrap_used = \"deny\"\n", "")
            .replace("panic = \"deny\"", "panic = { level = \"warn\" }");
        let problems = workspace_lints(&manifest(&lowered));
        assert_eq!(problems.len(), 1);
        assert!(
            problems[0]
                .text
                .contains("does not deny unwrap_used (missing), panic (at \"warn\")"),
            "{}",
            problems[0].text
        );
        let texts =
            |m: &Table| -> Vec<String> { workspace_lints(m).into_iter().map(|p| p.text).collect() };
        let none = texts(&Table::new());
        assert_eq!(none.len(), 2, "{none:?}");
        assert!(none[1].contains("does not forbid unsafe_code (missing)"));
        let deny = texts(&with("deny", &all.join("\n")));
        assert_eq!(deny.len(), 1, "{deny:?}");
        assert!(deny[0].contains("does not forbid unsafe_code (at \"deny\")"));
    }

    #[test]
    fn the_core_table_forbids_unsafe_code_whatever_the_workspace_says() {
        let manifest = "[workspace.lints.rust]\nunsafe_code = \"deny\""
            .parse::<Table>()
            .unwrap();
        let lints = core_lints(&manifest);
        let rust = lints.get("rust").and_then(Value::as_table).unwrap();
        assert_eq!(
            rust.get("unsafe_code").and_then(Value::as_str),
            Some("forbid")
        );
        let clippy = lints.get("clippy").and_then(Value::as_table).unwrap();
        for lint in FORBIDDEN {
            assert_eq!(clippy.get(lint).and_then(Value::as_str), Some("forbid"));
        }
    }

    #[test]
    fn the_table_of_a_crate_with_an_unsafe_site_denies_unsafe_code_and_keeps_the_rest() {
        let manifest = "[workspace.lints.rust]\nunsafe_code = \"forbid\"\n[workspace.lints.clippy]\npanic = \"deny\""
            .parse::<Table>()
            .unwrap();
        let lints = unsafe_site_lints(&manifest);
        let rust = lints.get("rust").and_then(Value::as_table).unwrap();
        assert_eq!(
            rust.get("unsafe_code").and_then(Value::as_str),
            Some("deny")
        );
        let clippy = lints.get("clippy").and_then(Value::as_table).unwrap();
        assert_eq!(clippy.get("panic").and_then(Value::as_str), Some("deny"));
    }

    #[test]
    fn the_peeled_commit_of_an_annotated_tag() {
        let listing = "1b14 refs/tags/t\nd73a refs/tags/t^{}\n";
        assert_eq!(tag_commit(listing, "refs/tags/t").as_deref(), Some("d73a"));
        assert_eq!(
            tag_commit("47c7 refs/tags/t\n", "refs/tags/t").as_deref(),
            Some("47c7")
        );
        assert_eq!(tag_commit("", "refs/tags/t"), None);
    }
}
