//! `cargo xtask conformance`: the hook that runs the seam specifications'
//! released suites against the relay. Each `conformance/<directory>/go.mod`
//! pins one specification of buildwarden/buildwarden-specs at a release (or,
//! while no tag is made for it, at one commit: `INTERIM`) and
//! names its command, `bw-conformance-<directory>`, in a tool directive.
//!
//! `conformance build`, unprivileged, builds each suite's command from its
//! own pin module, with `GOWORK=off`. Where a target of the host's system runs
//! the relay's binary ([`launches`]), which is on Linux, it also builds
//! relay-native as a release binary for the host's musl triple, checked to be
//! static (no `PT_INTERP`, no `DT_NEEDED`), stages it at
//! `target/conformance/relay`, checks that it refuses each malformed launch
//! with exit status 2 before it listens (FORM-29), and builds the image
//! `buildwarden-relay:conformance` when a target launches one. On a Mac, where
//! a target's launcher is `vz`, it builds and signs that launcher's runner
//! ([`VZRUN`]). On Linux, where a target's launcher is `firecracker`, it
//! fetches the pinned firecracker ([`crate::firecracker`]), on `x86_64` alone.
//! `conformance run`, as root where the targets need it, runs every suite against each target file in `conformance/targets/` whose
//! `os` names this host's and that needs no image, with no cargo,
//! rustup or `go build` in it. A target of an image, the appliance or the
//! unikernel ([`Kind`]), runs only when asked for ([`Select`]):
//! `conformance run -target <name>` runs every suite against each target
//! named, and `conformance run -smoke` the smoke set ([`SMOKE`]) against
//! the images of the host's architecture; either refuses an image that is
//! not built. `conformance` alone does both `build` and `run`. The
//! suites of a release ([`RELEASE_SUITES`]) check its files, not a running
//! relay: `build` builds them, and only `release check` runs them.

use std::path::{Path, PathBuf};

use toml::Value;

use crate::Result;
use crate::cmd::Cmd;
use crate::pins::read_toml;

pub const SPECS: &str = "github.com/buildwarden/buildwarden-specs";

/// The suites that check a release and not a running relay: `release check`
/// runs them (release.rs), and `conformance run` leaves them out. No relay is
/// driven through their harness beside another suite's, so it may be another
/// version than the rest's.
pub const RELEASE_SUITES: [&str; 4] = [
    "relay-release-forms",
    "relay-shape-linux-vm",
    "relay-shape-hyperv-vm",
    "relay-shape-oci-image",
];

/// The image an `oci` target runs.
pub const IMAGE: &str = "buildwarden-relay:conformance";

/// The harness's runner of a VM under Apple's Virtualization framework, which
/// the `vz` targets name and `appliance check-vz` starts too.
pub const VZRUN: &str = "target/conformance/bin/vzrun";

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
        pin_problem(suite, &text, INTERIM).map_or(Ok(()), |problem| {
            Err(format!("conformance/{suite}/go.mod: {problem}"))
        })?;
    }

    for suite in &suites {
        build_suite(root, suite)?;
    }
    let targets = read_targets(&targets(&dir.join("targets"))?)?;
    let host = host_os();
    let oci = launches(&targets, host, "oci");
    if oci || launches(&targets, host, "exec") {
        crate::relay::stage(root)?;
    } else {
        println!(
            "conformance: no target for this system runs the relay's binary, so none is built"
        );
    }
    if oci {
        crate::relay::image(root, IMAGE)?;
    }
    if launches(&targets, host, "vz") {
        let suite = suites
            .iter()
            .find(|suite| !RELEASE_SUITES.contains(&suite.as_str()))
            .ok_or("conformance/ has no pin module of a relay's suite")?;
        build_vzrun(root, &dir.join(suite))?;
    }
    if host == "linux" && launches(&targets, host, "firecracker") {
        crate::firecracker::fetch(root, std::env::consts::ARCH)?;
    }
    Ok(())
}

/// Builds and signs the harness's vzrun from the source in the harness module
/// that the pin module `pin` resolves to, never from a copy: its command line
/// is between it and the launcher of the same commit. The pins of the suites
/// that run against a relay name one harness, so any of them will do; building
/// its suite has fetched it. The
/// signature is ad hoc, with the one entitlement the framework asks for, so
/// it needs no certificate.
fn build_vzrun(root: &Path, pin: &Path) -> Result {
    let version = Cmd::new("swiftc", root).args(["--version"]).output();
    // Without Xcode's command line tools macOS has a swiftc that only says so.
    if !version.is_ok_and(|out| out.status.success()) {
        return Err("conformance: swiftc is not here: run xcode-select --install".into());
    }
    let harness = format!("{SPECS}/conformance");
    let module = Cmd::new("go", pin)
        .env("GOWORK", "off")
        .args(["list", "-m", "-f", "{{.Dir}}", &harness])
        .read()?;
    if module.trim().is_empty() {
        return Err(format!(
            "conformance: go has no directory for {harness}, which {} requires, so vzrun has no source",
            pin.display()
        ));
    }
    let source = Path::new(module.trim()).join("vzrun");
    Cmd::new("swiftc", root)
        .args(["-O", "-o", VZRUN])
        .args([source.join("main.swift").as_os_str()])
        .args(["-framework", "Virtualization"])
        .run()?;
    Cmd::new("codesign", root)
        .args(["-s", "-", "-f", "--entitlements"])
        .args([source.join("vzrun.entitlements").as_os_str()])
        .args([VZRUN])
        .run()?;
    println!("conformance: built and signed {VZRUN}");
    Ok(())
}

/// Whether a target of `host` is started by `launcher`. `exec` and `oci` run
/// the staged binary, as a process and in its image; `qemu`, `vz` and
/// `firecracker` boot an
/// image that is built, or taken from CI, on its own, so a system with no other
/// launcher, as a Mac, needs no relay built.
fn launches(targets: &[Target], host: &str, launcher: &str) -> bool {
    targets
        .iter()
        .any(|t| t.launcher == launcher && t.os.iter().any(|os| os == host))
}

/// Builds one suite's command from its pin module, and returns where it is.
pub fn build_suite(root: &Path, suite: &str) -> Result<PathBuf> {
    let exe = std::env::consts::EXE_SUFFIX;
    let out = root.join(format!(
        "target/conformance/bin/bw-conformance-{suite}{exe}"
    ));
    Cmd::new("go", &root.join("conformance").join(suite))
        .env("GOWORK", "off")
        .args(["build", "-buildvcs=false", "-o"])
        .args([out.as_os_str()])
        .args([format!("{SPECS}/{suite}/cmd/bw-conformance-{suite}")])
        .run()
        .map_err(|e| {
            format!(
                "{e}: bw-conformance-{suite} does not build from its pin module conformance/{suite}"
            )
        })?;
    println!("conformance: built bw-conformance-{suite}");
    Ok(out)
}

/// The smoke set (CONTRIBUTING.md, "Test tiers"): the cases `run -smoke`
/// runs against the images of the host's architecture, by suite, and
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

/// The smoke cases of suite for an image of arch.
pub fn smoke_cases(suite: &str, arch: &str) -> Vec<&'static str> {
    SMOKE
        .iter()
        .filter(|(s, _, every)| *s == suite && (arch == "x86_64" || *every))
        .map(|(_, case, _)| *case)
        .collect()
}

/// A kind of image a `qemu`, `vz` or `firecracker` target boots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// `target/appliance/<arch>/`, `cargo xtask appliance build`'s.
    Appliance,
    /// `target/unikernel/<arch>/`, `cargo xtask unikernel build`'s.
    Unikernel,
}

impl Kind {
    /// Its directory under `target/`, its command, and its name in a line.
    fn name(self) -> &'static str {
        match self {
            Self::Appliance => "appliance",
            Self::Unikernel => "unikernel",
        }
    }

    /// The files an image of the kind is.
    fn files(self) -> [&'static str; 2] {
        match self {
            Self::Appliance => ["vmlinuz", "initramfs"],
            Self::Unikernel => ["loader", "relay"],
        }
    }
}

/// The image a `qemu`, `vz` or `firecracker` target boots.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Image {
    kind: Kind,
    arch: String,
}

impl Image {
    /// The image of a target of `launcher`, whose table is of that name: its
    /// kernel is `target/<kind>/<arch>/<file>`.
    fn of(doc: &toml::Table, launcher: &str) -> Option<Self> {
        let kernel = doc.get(launcher)?.get("kernel")?.as_str()?;
        let mut parts = kernel.rsplit('/').skip(1);
        let arch = parts.next()?.to_string();
        let kind = match parts.next()? {
            "appliance" => Kind::Appliance,
            "unikernel" => Kind::Unikernel,
            _ => return None,
        };
        Some(Self { kind, arch })
    }
}

/// Which targets `conformance run` runs. No target of an image runs unasked.
#[derive(Debug, PartialEq, Eq)]
pub enum Select {
    /// Every suite against each target of the host's `os` that needs no
    /// image.
    Default,
    /// The smoke set against the images of the host's architecture, each on
    /// its kernel link: a frame link's target runs in full or not at all.
    Smoke,
    /// Every suite against each target named, by its file's stem.
    Named(Vec<String>),
}

impl Select {
    /// The selection `conformance run`'s flags make: none, `-smoke`, or
    /// one or more `-target <name>`; `None` for any other.
    pub fn parse(flags: &[&str]) -> Option<Self> {
        match flags {
            [] => Some(Self::Default),
            ["-smoke"] => Some(Self::Smoke),
            _ => {
                let mut names = Vec::new();
                for pair in flags.chunks(2) {
                    match pair {
                        ["-target", name] if !name.starts_with('-') => {
                            names.push((*name).to_string());
                        }
                        _ => return None,
                    }
                }
                Some(Self::Named(names))
            }
        }
    }
}

/// A target file as `conformance run` selects it.
struct Target {
    name: String,
    os: Vec<String>,
    /// How the harness starts it: `exec`, `oci`, `qemu`, `vz` or
    /// `firecracker`.
    launcher: String,
    /// The image it boots; `None` for a target that needs none.
    image: Option<Image>,
    /// Whether its build link is a frame link.
    frames: bool,
}

/// The indices of the targets to run, in order, and a line for each one
/// left out; or why the selection is refused. `built` says whether an
/// image is built.
fn select(
    targets: &[Target],
    select: &Select,
    host: &str,
    host_arch: &str,
    built: impl Fn(&Image) -> bool,
) -> Result<(Vec<usize>, Vec<String>)> {
    let not_built = |name: &str, image: &Image| {
        let (kind, arch) = (image.kind.name(), &image.arch);
        // CI keeps the appliance alone: it is the one a Mac boots unbuilt.
        let or = match image.kind {
            Kind::Appliance => format!(
                ", or take CI's artifact appliance-{arch} (CONTRIBUTING.md, \"The appliance\")"
            ),
            Kind::Unikernel => String::new(),
        };
        format!(
            "{name}'s {kind}, target/{kind}/{arch}, is not built: run `cargo xtask {kind} build` first{or}"
        )
    };
    let mut run = Vec::new();
    let mut lines = Vec::new();
    if let Select::Named(names) = select {
        for (i, wanted) in names.iter().enumerate() {
            if names[..i].contains(wanted) {
                return Err(format!("-target {wanted} is named twice"));
            }
            let Some(at) = targets.iter().position(|t| t.name == *wanted) else {
                let all: Vec<&str> = targets.iter().map(|t| t.name.as_str()).collect();
                return Err(format!(
                    "no target {wanted} in conformance/targets/; its targets are {}",
                    all.join(", ")
                ));
            };
            let t = &targets[at];
            if !t.os.iter().any(|os| os == host) {
                return Err(format!(
                    "{wanted} declares os {:?}, and this host's is {host}",
                    t.os
                ));
            }
            if let Some(image) = &t.image {
                if image.arch != host_arch {
                    return Err(format!(
                        "{wanted}'s {} is {:?}, and this host is {host_arch}",
                        image.kind.name(),
                        image.arch
                    ));
                }
                if !built(image) {
                    return Err(not_built(wanted, image));
                }
            }
            run.push(at);
        }
        return Ok((run, lines));
    }
    for (at, t) in targets.iter().enumerate() {
        let name = &t.name;
        if !t.os.iter().any(|os| os == host) {
            lines.push(format!(
                "leaving out {name}: it declares os {:?}, and this host's is {host}",
                t.os
            ));
            continue;
        }
        match (&t.image, select) {
            (None, Select::Smoke) => {
                lines.push(format!(
                    "leaving out {name}: -smoke runs only the appliance and the unikernel"
                ));
            }
            (Some(_), Select::Smoke) if t.frames => lines.push(format!(
                "leaving out {name}: -smoke runs an image on its kernel link only"
            )),
            (Some(image), Select::Default) => lines.push(format!(
                "leaving out {name}: {} target runs only when named with -target{}",
                match image.kind {
                    Kind::Appliance => "an appliance",
                    Kind::Unikernel => "a unikernel",
                },
                if t.frames { "" } else { ", or with -smoke" }
            )),
            (Some(image), Select::Smoke) if image.arch != host_arch => lines.push(format!(
                "leaving out {name}: its {} is {:?}, and this host is {host_arch}",
                image.kind.name(),
                image.arch
            )),
            (Some(image), _) if !built(image) => return Err(not_built(name, image)),
            _ => run.push(at),
        }
    }
    if run.is_empty() {
        return Err(if *select == Select::Smoke {
            format!(
                "no appliance or unikernel target in conformance/targets/ is for this host ({host}, {host_arch}), so no smoke case ran"
            )
        } else {
            format!(
                "no target in conformance/targets/ that needs no image declares os {host}, so no suite ran; a target of an image runs when named with -target"
            )
        });
    }
    Ok((run, lines))
}

/// The target files at paths, as `conformance run` selects them. A qemu, vz
/// or firecracker target whose image is of neither kind is refused.
fn read_targets(paths: &[PathBuf]) -> Result<Vec<Target>> {
    let mut targets = Vec::new();
    for path in paths {
        let doc = read_toml(path)?;
        // One whose image is neither kind is refused: nothing says
        // what builds it.
        let launcher = doc
            .get("launcher")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let image = if matches!(launcher, "qemu" | "vz" | "firecracker") {
            Some(Image::of(&doc, launcher).ok_or_else(|| {
                format!(
                    "{}: its {launcher}.kernel is not under target/appliance/<arch>/ or target/unikernel/<arch>/",
                    path.display()
                )
            })?)
        } else {
            None
        };
        targets.push(Target {
            name: path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            os: doc
                .get("os")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
            launcher: launcher.to_string(),
            image,
            frames: doc
                .get("relay")
                .and_then(|r| r.get("link"))
                .and_then(Value::as_str)
                == Some("frames"),
        });
    }
    Ok(targets)
}

pub fn run(root: &Path, which: &Select) -> Result {
    let dir = root.join("conformance");
    let mut suites = suites(&dir)?;
    suites.retain(|suite| !RELEASE_SUITES.contains(&suite.as_str()));
    let exe = std::env::consts::EXE_SUFFIX;
    let bin = root.join("target/conformance/bin");
    let paths = targets(&dir.join("targets"))?;
    if paths.is_empty() {
        println!(
            "conformance: no target in conformance/targets/, so no suite runs; the hook is inactive until the relay has a target"
        );
        return Ok(());
    }
    let host = host_os();
    let targets = read_targets(&paths)?;
    let built = |image: &Image| {
        let dir = root
            .join("target")
            .join(image.kind.name())
            .join(&image.arch);
        image.kind.files().iter().all(|f| dir.join(f).exists())
    };
    let (chosen, lines) = select(&targets, which, host, std::env::consts::ARCH, built)?;
    for line in lines {
        println!("conformance: {line}");
    }
    println!(
        "conformance: leaving out the suites {}: they check a release, with `cargo xtask release check`",
        RELEASE_SUITES.join(" and ")
    );
    let smoke = *which == Select::Smoke;
    let mut failed = Vec::new();
    for &at in &chosen {
        let (target, name) = (&paths[at], &targets[at].name);
        let arch = targets[at].image.as_ref().map_or("", |i| i.arch.as_str());
        for suite in &suites {
            let cases = if smoke {
                smoke_cases(suite, arch)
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
    if failed.is_empty() {
        let names: Vec<&str> = chosen.iter().map(|&at| targets[at].name.as_str()).collect();
        let what = if smoke {
            "the smoke set"
        } else {
            "every suite"
        };
        println!("conformance: {what} passed against {}", names.join(", "));
        Ok(())
    } else {
        Err(format!("suites failed: {}", failed.join(", ")))
    }
}

/// The host's system as Go's GOOS spells it, as target files do.
fn host_os() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        os => os,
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

fn targets(dir: &Path) -> Result<Vec<PathBuf>> {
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

/// The commits of the specifications a pin may name while no tag is made
/// for them (Jeff's relaxed pinning, 2026-12-11): each the head of the
/// specifications' pull request of an item that needs one here before its
/// tags are pushed. With none listed, every commit and every replace line is
/// refused, and each pin names a release.
///
/// An item that needs one adds it here, saying which pull request it is the
/// head of; the commit that moves the pins to the tags takes it out again.
const INTERIM: &[&str] = &[
    // relay-shape-oci-image: the head of buildwarden-specs#31, the shape
    // oci-image/v1 and the harness that starts its archive.
    "e65a6fdef27f",
];

/// What is wrong with a pin module, if anything: it must require its own
/// specification, at a release; and it may carry no replace line.
///
/// A pin may instead name one commit of `listed`, which is [`INTERIM`]: a
/// module of the specifications repository at a pseudo-version of it, and a
/// replace line that maps a module of it at a version to the same module at
/// a pseudo-version of it, which is how a harness version the branch requires
/// but that has no tag yet is resolved.
/// Every pseudo-version in a module names the same commit, so that a
/// specification is never run with a harness of another commit. Any other
/// commit is refused, as a release is asked for.
fn pin_problem(suite: &str, go_mod: &str, listed: &[&str]) -> Option<String> {
    let mut block = "";
    let mut own = false;
    // The interim commit the module's first pseudo-version named.
    let mut interim: Option<String> = None;
    let mut one_commit = |commit: &str| -> Option<String> {
        if !listed.contains(&commit) {
            return Some(format!("names commit {commit}"));
        }
        match &interim {
            Some(first) if first != commit => Some(format!(
                "names commits {first} and {commit}: every pseudo-version of a pin names one commit"
            )),
            Some(_) => None,
            None => {
                interim = Some(commit.to_owned());
                None
            }
        }
    };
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
            let Some(commit) = replace_to_commit(rest) else {
                return Some(format!(
                    "carries a replace line ({rest}): a pin names a release, as the specifications repository tagged it"
                ));
            };
            if let Some(problem) = one_commit(&commit) {
                return Some(format!(
                    "carries a replace line ({rest}) that {problem}: a pin names a release, as the specifications repository tagged it"
                ));
            }
        }
        if directive == "require" {
            let mut words = rest.split_whitespace();
            let (Some(module), Some(version)) = (words.next(), words.next()) else {
                continue;
            };
            if module == format!("{SPECS}/{suite}") {
                own = true;
            }
            if let Some(commit) =
                pseudo_commit(version).filter(|_| module.starts_with(&format!("{SPECS}/")))
                && let Some(problem) = one_commit(commit)
            {
                return Some(format!(
                    "requires {module} at {version}, a commit ({problem}): pin a release (vX.Y.Z, or -dev.N or -rc.N on a program trunk)"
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

    fn target(name: &str, appliance: Option<&str>) -> Target {
        Target {
            name: name.to_string(),
            os: vec!["linux".to_string()],
            launcher: if appliance.is_some() { "qemu" } else { "exec" }.to_string(),
            image: appliance.map(|arch| Image {
                kind: Kind::Appliance,
                arch: arch.to_string(),
            }),
            frames: false,
        }
    }

    fn unikernel(name: &str, frames: bool) -> Target {
        Target {
            launcher: "qemu".to_string(),
            image: Some(Image {
                kind: Kind::Unikernel,
                arch: "x86_64".to_string(),
            }),
            frames,
            ..target(name, None)
        }
    }

    fn relay_targets() -> Vec<Target> {
        vec![
            target("relay-appliance-aarch64", Some("aarch64")),
            target("relay-appliance-x86_64", Some("x86_64")),
            target("relay-container", None),
            Target {
                os: vec!["darwin".to_string()],
                ..target("relay-mac", None)
            },
            target("relay-vm", None),
        ]
    }

    fn names(targets: &[Target], chosen: &[usize]) -> Vec<String> {
        chosen.iter().map(|&at| targets[at].name.clone()).collect()
    }

    #[test]
    fn the_flags_parse_to_a_selection() {
        assert_eq!(Select::parse(&[]), Some(Select::Default));
        assert_eq!(Select::parse(&["-smoke"]), Some(Select::Smoke));
        assert_eq!(
            Select::parse(&["-target", "relay-vm", "-target", "relay-oci"]),
            Some(Select::Named(vec!["relay-vm".into(), "relay-oci".into()]))
        );
        for bad in [
            &["-target"][..],
            &["-target", "-smoke"],
            &["-smoke", "-target", "relay-vm"],
            &["-target", "relay-vm", "-smoke"],
            &["relay-vm"],
            &["-case", "x"],
        ] {
            assert_eq!(Select::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_default_runs_no_appliance_and_says_so() {
        let targets = relay_targets();
        let (chosen, lines) =
            select(&targets, &Select::Default, "linux", "x86_64", |_| true).unwrap();
        assert_eq!(names(&targets, &chosen), ["relay-container", "relay-vm"]);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[0].starts_with(
            "leaving out relay-appliance-aarch64: an appliance target runs only when named"
        ));
        assert!(lines[2].starts_with("leaving out relay-mac: it declares os"));
        let only_appliances = &targets[..2];
        let err = select(only_appliances, &Select::Default, "linux", "x86_64", |_| {
            true
        })
        .unwrap_err();
        assert!(err.contains("so no suite ran"), "{err}");
    }

    /// This repository's own targets.
    fn own_targets() -> Vec<Target> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../conformance/targets");
        read_targets(&super::targets(&dir).unwrap()).unwrap()
    }

    // The relay runs on Linux only: `conformance build` builds it there, and
    // on a Mac, whose targets all boot an image, and on a system with no
    // target it builds none.
    #[test]
    fn the_relay_is_built_only_where_a_target_runs_its_binary() {
        let targets = own_targets();
        // firecracker is one more launcher of an image, on Linux: it runs no
        // binary of the relay's, so the relay is built where it was.
        for (host, launchers) in [
            ("linux", &["exec", "oci", "qemu", "firecracker"][..]),
            ("darwin", &["qemu", "vz"]),
            ("windows", &[]),
        ] {
            for launcher in ["exec", "oci", "qemu", "vz", "firecracker"] {
                assert_eq!(
                    launches(&targets, host, launcher),
                    launchers.contains(&launcher),
                    "{host}, {launcher}"
                );
            }
        }
    }

    // A Mac has image targets alone: a run that names none must fail and say
    // how to name one, never pass with nothing run or pick one itself.
    #[test]
    fn a_run_that_names_no_target_on_a_mac_fails_and_says_how_to() {
        let err = select(
            &own_targets(),
            &Select::Default,
            "darwin",
            "aarch64",
            |_| true,
        )
        .unwrap_err();
        assert_eq!(
            err,
            "no target in conformance/targets/ that needs no image declares os darwin, so no suite ran; a target of an image runs when named with -target"
        );
    }

    // This repository's vz target boots the image CI built, as the qemu one
    // does: found by its own table, and refused with no image or on Linux.
    #[test]
    fn the_vz_target_runs_when_named_on_a_mac_with_its_image() {
        let targets = own_targets();
        let name = "relay-appliance-aarch64-vz";
        let vz = targets.iter().find(|t| t.name == name).unwrap();
        let image = Image {
            kind: Kind::Appliance,
            arch: "aarch64".to_string(),
        };
        assert_eq!((vz.launcher.as_str(), &vz.image), ("vz", &Some(image)));
        let pick = |host: &str, built: bool| {
            let named = Select::Named(vec![name.to_string()]);
            select(&targets, &named, host, "aarch64", |_| built)
                .map(|(chosen, _)| names(&targets, &chosen))
        };
        assert_eq!(pick("darwin", true).unwrap(), [name]);
        let err = pick("darwin", false).unwrap_err();
        assert!(
            err.starts_with(&format!(
                "{name}'s appliance, target/appliance/aarch64, is not built"
            )),
            "{err}"
        );
        let err = pick("linux", true).unwrap_err();
        assert!(err.contains("declares os [\"darwin\"]"), "{err}");
    }

    // This repository's firecracker target boots the appliance qemu boots,
    // found by its own table: it runs when named or by -smoke on x86_64, never
    // unasked, and is refused with no image or on another architecture.
    #[test]
    fn the_firecracker_target_runs_when_named_or_by_smoke_with_its_image() {
        let targets = own_targets();
        let name = "relay-appliance-x86_64-firecracker";
        let fc = targets.iter().find(|t| t.name == name).unwrap();
        let image = Image {
            kind: Kind::Appliance,
            arch: "x86_64".to_string(),
        };
        assert_eq!(
            (fc.launcher.as_str(), &fc.image, fc.frames),
            ("firecracker", &Some(image), false)
        );
        let named = Select::Named(vec![name.to_string()]);
        let pick = |which: &Select, arch: &str, built: bool| {
            select(&targets, which, "linux", arch, |_| built)
                .map(|(chosen, lines)| (names(&targets, &chosen), lines))
        };
        assert_eq!(pick(&named, "x86_64", true).unwrap().0, [name]);
        let (smoke, _) = pick(&Select::Smoke, "x86_64", true).unwrap();
        assert!(smoke.iter().any(|n| n == name), "{smoke:?}");
        let (chosen, lines) = pick(&Select::Default, "x86_64", true).unwrap();
        assert!(!chosen.iter().any(|n| n == name), "{chosen:?}");
        assert!(lines.contains(&format!(
            "leaving out {name}: an appliance target runs only when named with -target, or with -smoke"
        )));
        let err = pick(&named, "x86_64", false).unwrap_err();
        assert!(
            err.starts_with(&format!(
                "{name}'s appliance, target/appliance/x86_64, is not built"
            )),
            "{err}"
        );
        let err = pick(&named, "aarch64", true).unwrap_err();
        assert!(
            err.contains("appliance is \"x86_64\", and this host is aarch64"),
            "{err}"
        );
        let (smoke, _) = pick(&Select::Smoke, "aarch64", true).unwrap();
        assert!(!smoke.iter().any(|n| n == name), "{smoke:?}");
    }

    #[test]
    fn the_smoke_set_runs_the_built_appliance_of_the_hosts_architecture() {
        let targets = relay_targets();
        let (chosen, lines) =
            select(&targets, &Select::Smoke, "linux", "x86_64", |_| true).unwrap();
        assert_eq!(names(&targets, &chosen), ["relay-appliance-x86_64"]);
        assert!(
            lines[0].contains("its appliance is \"aarch64\""),
            "{lines:?}"
        );
        let err = select(&targets, &Select::Smoke, "linux", "x86_64", |image| {
            image.arch != "x86_64"
        })
        .unwrap_err();
        assert_eq!(
            err,
            "relay-appliance-x86_64's appliance, target/appliance/x86_64, is not built: run `cargo xtask appliance build` first, or take CI's artifact appliance-x86_64 (CONTRIBUTING.md, \"The appliance\")"
        );
        let err = select(&targets, &Select::Smoke, "linux", "riscv64", |_| true).unwrap_err();
        assert!(err.contains("no smoke case ran"), "{err}");
    }

    #[test]
    fn named_targets_run_in_full_or_are_refused() {
        let targets = relay_targets();
        let named =
            |names: &[&str]| Select::Named(names.iter().map(|n| (*n).to_string()).collect());
        let (chosen, lines) = select(
            &targets,
            &named(&["relay-appliance-x86_64", "relay-vm"]),
            "linux",
            "x86_64",
            |_| true,
        )
        .unwrap();
        assert_eq!(
            names(&targets, &chosen),
            ["relay-appliance-x86_64", "relay-vm"]
        );
        assert_eq!(lines, Vec::<String>::new());
        for (names, built, refusal) in [
            (
                &["relay-appliance-x86_64"][..],
                false,
                "is not built: run `cargo xtask appliance build` first",
            ),
            (
                &["relay-appliance-aarch64"],
                true,
                "appliance is \"aarch64\", and this host is x86_64",
            ),
            (&["relay-mac"], true, "declares os [\"darwin\"]"),
            (
                &["relay-nothing"],
                true,
                "no target relay-nothing in conformance/targets/; its targets are relay-appliance-aarch64,",
            ),
            (
                &["relay-vm", "relay-vm"],
                true,
                "-target relay-vm is named twice",
            ),
        ] {
            let err = select(&targets, &named(names), "linux", "x86_64", |_| built).unwrap_err();
            assert!(err.contains(refusal), "{names:?}: {err}");
        }
    }

    // The unikernel's two targets beside the appliance's: neither runs
    // unasked, the smoke set takes the one on a kernel link, and each names
    // its own command when it is not built.
    #[test]
    fn a_unikernel_runs_when_named_or_in_the_smoke_set() {
        let targets = vec![
            target("relay-appliance-x86_64", Some("x86_64")),
            unikernel("relay-unikernel-x86_64", false),
            unikernel("relay-unikernel-x86_64-frames", true),
            target("relay-vm", None),
        ];
        let pick = |which: &Select, built: fn(&Image) -> bool| {
            select(&targets, which, "linux", "x86_64", built)
                .map(|(chosen, lines)| (names(&targets, &chosen), lines))
        };
        let (chosen, lines) = pick(&Select::Default, |_| true).unwrap();
        assert_eq!(chosen, ["relay-vm"]);
        assert_eq!(
            lines[1..],
            [
                "leaving out relay-unikernel-x86_64: a unikernel target runs only when named with -target, or with -smoke",
                "leaving out relay-unikernel-x86_64-frames: a unikernel target runs only when named with -target",
            ]
        );
        let (chosen, _) = pick(&Select::Smoke, |_| true).unwrap();
        assert_eq!(chosen, ["relay-appliance-x86_64", "relay-unikernel-x86_64"]);
        let frames = Select::Named(vec!["relay-unikernel-x86_64-frames".into()]);
        let (chosen, _) = pick(&frames, |_| true).unwrap();
        assert_eq!(chosen, ["relay-unikernel-x86_64-frames"]);
        for (which, name) in [
            (&Select::Smoke, "relay-unikernel-x86_64"),
            (&frames, "relay-unikernel-x86_64-frames"),
        ] {
            assert_eq!(
                pick(which, |image| image.kind == Kind::Appliance).unwrap_err(),
                format!(
                    "{name}'s unikernel, target/unikernel/x86_64, is not built: run `cargo xtask unikernel build` first"
                )
            );
        }
    }

    #[test]
    fn an_images_kind_and_architecture_are_its_kernels_directories() {
        let doc: toml::Table = "[qemu]\nkernel = \"../../target/appliance/aarch64/vmlinuz\"\n"
            .parse()
            .unwrap();
        assert_eq!(
            Image::of(&doc, "qemu"),
            Some(Image {
                kind: Kind::Appliance,
                arch: "aarch64".to_string()
            })
        );
        let doc: toml::Table = "[qemu]\nkernel = \"../../target/unikernel/x86_64/loader\"\n"
            .parse()
            .unwrap();
        assert_eq!(
            Image::of(&doc, "qemu"),
            Some(Image {
                kind: Kind::Unikernel,
                arch: "x86_64".to_string()
            })
        );
        let doc: toml::Table = "[qemu]\nkernel = \"../../target/other/x86_64/bzImage\"\n"
            .parse()
            .unwrap();
        assert_eq!(Image::of(&doc, "qemu"), None);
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

    /// Two commits as [`INTERIM`] lists them while an item needs one, so that
    /// what a listed commit may do stays tested while the list is empty.
    const LISTED: &[&str] = &["6bffa3e02f69", "a97e5c2c083e"];

    #[test]
    fn a_release_pin_passes() {
        assert_eq!(pin_problem("relay-claim", PIN, &[]), None);
    }

    // With no commit listed, as between items that need one, every commit is
    // refused, in a requirement and in a replace line; a listed one passes.
    #[test]
    fn a_pseudo_version_fails_but_of_an_interim_commit() {
        for version in [
            "v0.1.1-0.20261201120000-abcdef012345",
            "v0.0.0-20261201120000-abcdef012345",
            "v0.2.0-dev.1.0.20261201120000-abcdef012345",
        ] {
            let pin = PIN.replace(
                "buildwarden-specs/relay-claim v0.1.0",
                &format!("buildwarden-specs/relay-claim {version}"),
            );
            let problem = pin_problem("relay-claim", &pin, LISTED).unwrap();
            assert!(problem.contains("a commit"), "{version}: {problem}");
            for commit in LISTED {
                let interim = pin.replace("abcdef012345", commit);
                assert_eq!(
                    pin_problem("relay-claim", &interim, LISTED),
                    None,
                    "{version}"
                );
                let problem = pin_problem("relay-claim", &interim, &[]).unwrap();
                assert!(problem.contains("a commit"), "{version}: {problem}");
            }
        }
        let harness = PIN.replace(
            "conformance v0.1.0",
            "conformance v0.0.0-20261201120000-abcdef012345",
        );
        assert!(pin_problem("relay-claim", &harness, LISTED).is_some());
        for commit in LISTED {
            let pin = format!(
                "{}\nreplace github.com/buildwarden/buildwarden-specs/conformance v0.3.0-dev.3 => github.com/buildwarden/buildwarden-specs/conformance v0.3.0-dev.2.0.20261201120000-{commit}\n",
                PIN.replace(
                    "relay-claim v0.1.0",
                    &format!("relay-claim v0.2.0-dev.1.0.20261201120000-{commit}")
                )
            );
            assert_eq!(pin_problem("relay-claim", &pin, LISTED), None, "{commit}");
            // The replace line alone, over a released specification.
            let replaced = pin.replace(
                &format!("relay-claim v0.2.0-dev.1.0.20261201120000-{commit}"),
                "relay-claim v0.2.0-dev.2",
            );
            let problem = pin_problem("relay-claim", &replaced, &[]).unwrap();
            assert!(problem.contains("a replace line"), "{commit}: {problem}");
        }
    }

    // A specification at one interim commit run with the harness of
    // another is not what either commit was tested with: refused, whether
    // the second commit is in a require or in the replace line.
    #[test]
    fn interim_commits_mixed_in_one_module_fail() {
        let [first, second] = LISTED else {
            panic!("two commits")
        };
        let pin = PIN.replace(
            "relay-claim v0.1.0",
            &format!("relay-claim v0.2.0-dev.1.0.20261201120000-{first}"),
        );
        let replaced = format!(
            "{pin}\nreplace github.com/buildwarden/buildwarden-specs/conformance v0.3.0-dev.3 => github.com/buildwarden/buildwarden-specs/conformance v0.3.0-dev.2.0.20261201120000-{second}\n"
        );
        let problem = pin_problem("relay-claim", &replaced, LISTED).unwrap();
        assert!(problem.contains("one commit"), "{problem}");
        let required = pin.replace(
            "conformance v0.1.0",
            &format!("conformance v0.3.0-dev.2.0.20261201120000-{second}"),
        );
        let problem = pin_problem("relay-claim", &required, LISTED).unwrap();
        assert!(problem.contains("one commit"), "{problem}");
    }

    #[test]
    fn a_pre_release_passes() {
        let pin = PIN.replace("relay-claim v0.1.0", "relay-claim v0.2.0-dev.3");
        assert_eq!(pin_problem("relay-claim", &pin, &[]), None);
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
            let problem = pin_problem("relay-claim", &pin, LISTED).unwrap();
            assert!(problem.contains("replace"), "{problem}");
        }
    }

    /// A pin module is its go.mod and go.sum and nothing else: `go build`
    /// run by hand in one writes the suite's binary beside them, which
    /// `conformance build` never does (it builds into target/conformance/bin/),
    /// and that binary was once committed. This fails while one is there.
    #[test]
    fn a_pin_module_holds_only_go_mod_and_go_sum() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../conformance");
        for suite in suites(&dir).unwrap() {
            let mut files: Vec<String> = std::fs::read_dir(dir.join(&suite))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            files.sort();
            assert_eq!(files, ["go.mod", "go.sum"], "conformance/{suite}");
        }
    }

    #[test]
    fn this_repository_s_pins_pass() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../conformance");
        for suite in suites(&dir).unwrap() {
            let go_mod = std::fs::read_to_string(dir.join(&suite).join("go.mod")).unwrap();
            assert_eq!(pin_problem(&suite, &go_mod, INTERIM), None, "{suite}");
        }
    }

    #[test]
    fn a_module_for_another_specification_fails() {
        assert!(
            pin_problem("relay-guest-api", PIN, &[])
                .unwrap()
                .contains("does not require")
        );
    }
}
