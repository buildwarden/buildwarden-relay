//! `cargo xtask lint-sources`: a syntactic scan of every `.rs` file under
//! `crates/*/src/` and, for all but the filesystem, process and socket
//! paths, which it uses, of the appliance's init's. Clippy sees only the cfg branches the gate compiles, the
//! host's and the Hermit targets'; this reads the tokens, so it covers every
//! branch and every macro's input for what it scans for. It fails on a path
//! or `use` of the filesystem and process APIs the relay may not use, on the
//! keyword `unsafe`, on a feature gate in relay-core (the crate whose
//! Cargo.toml names that package, wherever it sits), on an `allow` or
//! `expect` of a lint the workspace holds, and on a cfg that hides code from
//! clippy. There is no suppression: an exception is a change to the relay's
//! design. The exceptions there are, host mode's adoption of its frame
//! socket (Jeff, m3-relay-host-mode q3) and the unikernel's opening of its
//! packet socket (Jeff, m3-relay-unikernel q1), are each one `unsafe` block
//! and one `allow(unsafe_code)` in one file, [`SITES`]: the block must hold
//! what is written there and nothing else, and a second of either, or either
//! anywhere else, is reported.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use proc_macro2::{Delimiter, Spacing, TokenStream, TokenTree};
use toml::Value;

use crate::Result;
use crate::pins;

/// The paths the relay may not name, and what each is reported as. `*`
/// stands for any one segment. A path that starts with one of these is
/// banned; `std::process::{exit,abort,id}` are not among them.
const BANNED: [(&[&str], &str); 12] = [
    (&["std", "fs"], "std::fs"),
    (&["std", "process", "Command"], "std::process::Command"),
    (&["std", "process", "Child"], "std::process::Child"),
    (&["std", "process", "Stdio"], "std::process::Stdio"),
    (&["std", "os", "*", "fs"], "std::os::*::fs"),
    (&["std", "os", "*", "process"], "std::os::*::process"),
    (&["tokio", "fs"], "tokio::fs"),
    (&["tokio", "process"], "tokio::process"),
    (&["async_std", "fs"], "async_std::fs"),
    (&["async_process"], "async_process"),
    (&["smol", "fs"], "smol::fs"),
    (&["smol", "process"], "smol::process"),
];

/// The paths relay-core may not name besides: the sockets, which only an
/// entry point opens (design, Decision 9).
const CORE_BANNED: [(&[&str], &str); 4] = [
    (&["tokio", "net"], "tokio::net"),
    (&["std", "net", "TcpStream"], "std::net::TcpStream"),
    (&["std", "net", "TcpListener"], "std::net::TcpListener"),
    (&["std", "net", "UdpSocket"], "std::net::UdpSocket"),
];

/// What the scan reports for the keyword, for a feature gate and for a lint
/// suppression.
pub const UNSAFE: &str = "unsafe";
pub const FEATURE_GATE: &str = "#![feature]";
pub const SUPPRESSION: &str = "lint suppression";

/// A file that may hold one `unsafe` block and one `allow(unsafe_code)` over
/// it, and all the block may hold.
pub struct Site {
    /// The file, from the root.
    pub file: &'static str,
    block: &'static str,
}

/// The files with an `unsafe` site: the frame socket's adoption, and the
/// packet socket's opening.
pub const SITES: [Site; 2] = [
    Site {
        file: "crates/relay-native/src/unix/frames.rs",
        block: "OwnedFd::from_raw_fd(fd)",
    },
    Site {
        file: "crates/relay-hermit/src/link.rs",
        block: "match hermit_abi::socket(AF_PACKET, SOCK_RAW | hermit_abi::SOCK_NONBLOCK, 0) {
            fd if fd >= 0 => Ok(OwnedFd::from_raw_fd(fd)),
            errno => Err(io::Error::from_raw_os_error(-errno)),
        }",
    },
];

/// The lints an `allow` or `expect` may not name in relay code: every clippy
/// lint, `unsafe_code`, and `warnings`, which would silence what
/// `-D warnings` makes an error.
const HELD_LINTS: [&str; 3] = ["clippy", "unsafe_code", "warnings"];

/// One thing the scan found.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    pub line: usize,
    /// The banned path's pattern, `unsafe`, `#![feature]` or a lint
    /// suppression.
    pub rule: &'static str,
    /// What was written.
    pub text: String,
}

pub fn run(root: &Path) -> Result {
    let mut count = 0;
    let files = files(root)?;
    for (path, core) in &files {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let shown = path
            .strip_prefix(root)
            .unwrap_or(path)
            .display()
            .to_string();
        for finding in scan_file(root, path, &text, *core).map_err(|e| format!("{shown}: {e}"))? {
            eprintln!(
                "lint-sources: {shown}:{}: {} ({})",
                finding.line, finding.text, finding.rule
            );
            count += 1;
        }
    }
    if count > 0 {
        return Err(format!(
            "{count} forbidden use(s) in crates/*/src and appliance/init/src (above); docs/invariants.md says why each is forbidden"
        ));
    }
    println!(
        "lint-sources: {} file(s) under crates/*/src and appliance/init/src, nothing forbidden",
        files.len()
    );
    Ok(())
}

/// Every `.rs` file under `crates/*/src/` and the init's `src/`, each with whether it is
/// relay-core's: whether the crate's Cargo.toml names the package
/// `pins::CORE`, as check-pins finds it, whatever its directory is called.
pub fn files(root: &Path) -> Result<Vec<(PathBuf, bool)>> {
    let crates = root.join("crates");
    let entries =
        std::fs::read_dir(&crates).map_err(|e| format!("cannot read {}: {e}", crates.display()))?;
    let mut files = Vec::new();
    for entry in entries.filter_map(std::result::Result::ok) {
        let src = entry.path().join("src");
        if src.is_dir() {
            let core = is_core(&entry.path())?;
            let mut found = Vec::new();
            rust_files(&src, &mut found)?;
            files.extend(found.into_iter().map(|path| (path, core)));
        }
    }
    let init = root.join(pins::INIT).join("src");
    if init.is_dir() {
        let mut found = Vec::new();
        rust_files(&init, &mut found)?;
        files.extend(found.into_iter().map(|path| (path, false)));
    }
    files.sort();
    Ok(files)
}

/// Scans the file at `path` under `root`, one of [`files`], as what it is:
/// relay-core's, one with a site of [`SITES`], or the init's, which may name
/// the filesystem, processes and sockets and is held to the rest, the
/// feature gate included.
pub fn scan_file(root: &Path, path: &Path, text: &str, core: bool) -> Result<Vec<Finding>> {
    let init = path.starts_with(root.join(pins::INIT));
    let mut findings = scan_site(text, core || init, site(root, path))?;
    if init {
        findings.retain(|f| [UNSAFE, FEATURE_GATE, SUPPRESSION].contains(&f.rule));
    }
    Ok(findings)
}

/// The [`SITES`] entry of `path`, under `root`, if it has one.
#[must_use]
pub fn site(root: &Path, path: &Path) -> Option<&'static Site> {
    let file = path.strip_prefix(root).ok()?;
    SITES.iter().find(|site| file == Path::new(site.file))
}

/// Whether the crate at dir is `pins::CORE`: its Cargo.toml's package name.
/// A directory with no Cargo.toml is no package, so not relay-core; one
/// whose Cargo.toml does not parse is an error, not a guess.
fn is_core(dir: &Path) -> Result<bool> {
    let manifest = dir.join("Cargo.toml");
    if !manifest.exists() {
        return Ok(false);
    }
    let doc = pins::read_toml(&manifest)?;
    Ok(doc
        .get("package")
        .and_then(Value::as_table)
        .and_then(|p| p.get("name"))
        .and_then(Value::as_str)
        == Some(pins::CORE))
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    for entry in entries.filter_map(std::result::Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out)?;
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

/// A path written in the source: its segments and the line it starts on.
struct Written {
    segments: Vec<String>,
    line: usize,
}

/// One path a `use` brings in: `glob` for `path::*`, and the name it binds
/// otherwise (its last segment, or its `as` name).
struct Import {
    segments: Vec<String>,
    glob: bool,
    binds: Option<String>,
    line: usize,
}

#[derive(Default)]
struct Tokens {
    paths: Vec<Written>,
    imports: Vec<Import>,
    findings: Vec<Finding>,
    /// The file's entry in [`SITES`].
    site: Option<&'static Site>,
    /// The lines of the site's `unsafe` block, and of an
    /// `allow(unsafe_code)`, in a file of [`SITES`]: one of each is allowed.
    site_blocks: Vec<usize>,
    site_allows: Vec<usize>,
}

/// Scans one file's source. `core` is whether it is relay-core's, where a
/// feature gate and the sockets are forbidden too.
pub fn scan(source: &str, core: bool) -> Result<Vec<Finding>> {
    scan_site(source, core, None)
}

/// Scans one file's source; `site` is its entry in [`SITES`], with which one
/// such block and one `allow(unsafe_code)` are allowed.
pub fn scan_site(source: &str, core: bool, site: Option<&'static Site>) -> Result<Vec<Finding>> {
    let stream = TokenStream::from_str(source).map_err(|e| format!("does not tokenize: {e}"))?;
    let mut tokens = Tokens {
        site,
        ..Tokens::default()
    };
    walk(stream, core, &mut tokens);
    // One of each, and the allow only beside the block.
    if tokens.site_blocks.len() > 1 {
        for &line in &tokens.site_blocks {
            tokens.findings.push(Finding {
                line,
                rule: UNSAFE,
                text: "unsafe".into(),
            });
        }
    }
    if tokens.site_allows.len() > 1 || tokens.site_blocks.len() != 1 {
        for &line in &tokens.site_allows {
            tokens.findings.push(Finding {
                line,
                rule: SUPPRESSION,
                text: "allow(unsafe_code)".into(),
            });
        }
    }

    // What each name a `use` binds stands for, so that `process::Command`
    // after `use std::process;` is read as `std::process::Command`. Scopes
    // are not told apart: a name bound anywhere in the file counts.
    let mut names: BTreeMap<String, Vec<Vec<String>>> = BTreeMap::new();
    for import in &tokens.imports {
        if let Some(name) = &import.binds {
            names
                .entry(name.clone())
                .or_default()
                .push(import.segments.clone());
        }
    }
    let mut findings = tokens.findings;
    for import in &tokens.imports {
        for full in expand(&import.segments, &names) {
            let rule = if import.glob {
                brings_in(&full, core)
            } else {
                banned(&full, core)
            };
            if let Some(rule) = rule {
                let star = if import.glob { "::*" } else { "" };
                findings.push(Finding {
                    line: import.line,
                    rule,
                    text: format!("use {}{star}", full.join("::")),
                });
            }
        }
    }
    for path in &tokens.paths {
        for full in expand(&path.segments, &names) {
            if let Some(rule) = banned(&full, core) {
                findings.push(Finding {
                    line: path.line,
                    rule,
                    text: path.segments.join("::"),
                });
            }
        }
    }
    findings.sort();
    findings.dedup_by(|a, b| a.line == b.line && a.rule == b.rule);
    Ok(findings)
}

/// The full paths a written path may stand for: itself, and each expansion
/// of its first segment through the names `use` binds.
fn expand(segments: &[String], names: &BTreeMap<String, Vec<Vec<String>>>) -> Vec<Vec<String>> {
    let mut out = vec![segments.to_vec()];
    let mut frontier = vec![segments.to_vec()];
    for _ in 0..8 {
        let mut next = Vec::new();
        for path in &frontier {
            let Some((first, rest)) = path.split_first() else {
                continue;
            };
            for target in names.get(first).into_iter().flatten() {
                if path.len() > 1 || target != path {
                    let mut full = target.clone();
                    full.extend_from_slice(rest);
                    if !out.contains(&full) {
                        out.push(full.clone());
                        next.push(full);
                    }
                }
            }
        }
        if next.is_empty() {
            break;
        }
        frontier = next;
    }
    out
}

fn matches(pattern: &[&str], segments: &[String]) -> bool {
    pattern
        .iter()
        .zip(segments)
        .all(|(p, s)| *p == "*" || p == s)
}

/// The patterns banned in a file: relay-core's when `core`.
fn patterns(core: bool) -> impl Iterator<Item = &'static (&'static [&'static str], &'static str)> {
    let extra: &'static [(&'static [&'static str], &'static str)] =
        if core { &CORE_BANNED } else { &[] };
    BANNED.iter().chain(extra)
}

/// The banned pattern a path starts with.
fn banned(segments: &[String], core: bool) -> Option<&'static str> {
    patterns(core)
        .find(|(pattern, _)| segments.len() >= pattern.len() && matches(pattern, segments))
        .map(|(_, rule)| *rule)
}

/// The banned pattern a glob import of the path brings in: one the path
/// itself starts with, or one under it.
fn brings_in(segments: &[String], core: bool) -> Option<&'static str> {
    banned(segments, core).or_else(|| {
        patterns(core)
            .find(|(pattern, _)| pattern.len() > segments.len() && matches(pattern, segments))
            .map(|(_, rule)| *rule)
    })
}

fn line(tree: &TokenTree) -> usize {
    tree.span().start().line
}

fn ident(tree: Option<&TokenTree>) -> Option<String> {
    match tree {
        Some(TokenTree::Ident(i)) => {
            let name = i.to_string();
            Some(name.strip_prefix("r#").map_or(name.clone(), str::to_string))
        }
        _ => None,
    }
}

fn is_punct(tree: Option<&TokenTree>, ch: char) -> bool {
    matches!(tree, Some(TokenTree::Punct(p)) if p.as_char() == ch)
}

/// Whether `::` starts at i.
fn is_path_sep(trees: &[TokenTree], i: usize) -> bool {
    matches!(trees.get(i), Some(TokenTree::Punct(p)) if p.as_char() == ':' && p.spacing() == Spacing::Joint)
        && is_punct(trees.get(i + 1), ':')
}

fn walk(stream: TokenStream, core: bool, out: &mut Tokens) {
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    let mut i = 0;
    while i < trees.len() {
        let tree = &trees[i];
        if let TokenTree::Group(group) = tree {
            walk(group.stream(), core, out);
            i += 1;
            continue;
        }
        if core
            && is_punct(Some(tree), '#')
            && is_punct(trees.get(i + 1), '!')
            && let Some(TokenTree::Group(attr)) = trees.get(i + 2)
            && attr.delimiter() == Delimiter::Bracket
            && has_feature(attr.stream())
        {
            out.findings.push(Finding {
                line: line(tree),
                rule: FEATURE_GATE,
                text: format!("#![{}]", attr.stream()),
            });
        }
        if let Some(text) = suppression(&trees, i) {
            if out.site.is_some() && text == "allow(unsafe_code)" {
                out.site_allows.push(line(tree));
                i += 1;
                continue;
            }
            out.findings.push(Finding {
                line: line(tree),
                rule: SUPPRESSION,
                text,
            });
        }
        if matches!(tree, TokenTree::Ident(i) if i == "unsafe") {
            if out
                .site
                .is_some_and(|site| is_block(trees.get(i + 1), site.block))
            {
                out.site_blocks.push(line(tree));
                i += 1;
                continue;
            }
            out.findings.push(Finding {
                line: line(tree),
                rule: UNSAFE,
                text: "unsafe".into(),
            });
            i += 1;
            continue;
        }
        match ident(Some(tree)).as_deref() {
            Some("use") => {
                let at = line(tree);
                i = use_tree(&trees, i + 1, &[], at, &mut out.imports);
            }
            Some(_) => {
                let start = line(tree);
                let mut segments = Vec::new();
                while let Some(name) = ident(trees.get(i)) {
                    segments.push(name);
                    if is_path_sep(&trees, i + 1) && ident(trees.get(i + 3)).is_some() {
                        i += 3;
                    } else {
                        i += 1;
                        break;
                    }
                }
                if segments.len() > 1 {
                    out.paths.push(Written {
                        segments,
                        line: start,
                    });
                }
            }
            None if is_path_sep(&trees, i) => i += 2,
            None => i += 1,
        }
    }
}

/// Whether `tree` is a block that holds `source`, token for token, and
/// nothing else.
fn is_block(tree: Option<&TokenTree>, source: &str) -> bool {
    let Some(TokenTree::Group(block)) = tree else {
        return false;
    };
    block.delimiter() == Delimiter::Brace
        && TokenStream::from_str(source)
            .is_ok_and(|want| want.to_string() == block.stream().to_string())
}

/// Whether an inner attribute enables a feature gate: `feature(...)`, at its
/// top level or inside `cfg_attr`.
fn has_feature(stream: TokenStream) -> bool {
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    trees.iter().enumerate().any(|(i, tree)| match tree {
        TokenTree::Ident(name) => {
            name == "feature"
                && matches!(trees.get(i + 1), Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Parenthesis)
        }
        TokenTree::Group(group) => has_feature(group.stream()),
        _ => false,
    })
}

/// What starts at i, if it suppresses a lint the workspace holds or hides
/// code from clippy: `allow(..)` or `expect(..)` naming one of `HELD_LINTS`;
/// `clippy::msrv`, which moves the bound `incompatible_msrv` checks; or a
/// `cfg(..)` or `cfg_attr(..)` whose condition names `clippy`, which compiles
/// code clippy never sees. It is matched wherever it is written, in an
/// attribute or in a macro's input that may become one, and a raw identifier
/// (`r#allow`) counts as the name it spells.
fn suppression(trees: &[TokenTree], i: usize) -> Option<String> {
    let name = ident(trees.get(i))?;
    let args = match trees.get(i + 1) {
        Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Parenthesis => Some(g.stream()),
        _ => None,
    };
    let found = match (name.as_str(), &args) {
        ("allow" | "expect", Some(args)) => names_held_lint(args.clone()),
        ("cfg" | "cfg_attr", Some(args)) => names_clippy_cfg(args.clone()),
        ("clippy", _) => {
            is_path_sep(trees, i + 1) && ident(trees.get(i + 3)).as_deref() == Some("msrv")
        }
        _ => false,
    };
    found.then(|| match args {
        Some(args) => format!("{name}({args})"),
        None => "clippy::msrv".to_string(),
    })
}

/// Whether a cfg condition names the `clippy` cfg, which clippy sets: a bare
/// `clippy`, not the start of a path such as `clippy::unwrap_used`.
fn names_clippy_cfg(stream: TokenStream) -> bool {
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    trees.iter().enumerate().any(|(i, tree)| match tree {
        TokenTree::Group(group) => names_clippy_cfg(group.stream()),
        _ => ident(Some(tree)).as_deref() == Some("clippy") && !is_path_sep(&trees, i + 1),
    })
}

/// Whether a lint list names one of `HELD_LINTS`, or a clippy lint.
fn names_held_lint(stream: TokenStream) -> bool {
    stream
        .into_iter()
        .any(|tree| ident(Some(&tree)).is_some_and(|name| HELD_LINTS.contains(&name.as_str())))
}

/// Reads the use tree that starts at i, adding each path it brings in to
/// out, and returns the index after it.
fn use_tree(
    trees: &[TokenTree],
    mut i: usize,
    prefix: &[String],
    line: usize,
    out: &mut Vec<Import>,
) -> usize {
    let mut segments = prefix.to_vec();
    if is_path_sep(trees, i) {
        i += 2;
    }
    loop {
        match trees.get(i) {
            Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Brace => {
                let inner: Vec<TokenTree> = group.stream().into_iter().collect();
                let mut j = 0;
                while j < inner.len() {
                    j = use_tree(&inner, j, &segments, line, out);
                    while j < inner.len() && !is_punct(inner.get(j), ',') {
                        j += 1;
                    }
                    j += 1;
                }
                return i + 1;
            }
            Some(TokenTree::Punct(p)) if p.as_char() == '*' => {
                out.push(Import {
                    segments,
                    glob: true,
                    binds: None,
                    line,
                });
                return i + 1;
            }
            tree => {
                let Some(name) = ident(tree) else {
                    return i;
                };
                i += 1;
                if is_path_sep(trees, i) {
                    segments.push(name);
                    i += 2;
                    continue;
                }
                let mut binds = if name == "self" {
                    segments.last().cloned()
                } else {
                    segments.push(name.clone());
                    Some(name)
                };
                if ident(trees.get(i)).as_deref() == Some("as") {
                    binds = ident(trees.get(i + 1)).filter(|n| n != "_");
                    i += 2;
                }
                out.push(Import {
                    segments,
                    glob: false,
                    binds,
                    line,
                });
                return i;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(source: &str) -> Vec<&'static str> {
        scan(source, false)
            .unwrap()
            .into_iter()
            .map(|f| f.rule)
            .collect()
    }

    #[test]
    fn allowed_code_passes() {
        let source = r#"
            //! Mentions std::fs and unsafe in a comment.
            use std::process::{exit, abort, id};
            use std::io::{self, Read};
            use crate::fs::Store;
            mod fs { pub struct Store; }
            /// Docs may say unsafe and std::fs::read.
            pub fn f() -> u32 {
                let s = "std::fs::read and unsafe in a string";
                let _ = s;
                std::process::id()
            }
        "#;
        assert_eq!(rules(source), Vec::<&str>::new());
    }

    #[test]
    fn paths_uses_and_globs() {
        let cases: [(&str, &str); 12] = [
            ("fn f() { std::fs::read(\"x\"); }", "std::fs"),
            ("fn f() { ::std::fs::read(\"x\"); }", "std::fs"),
            ("use std::fs;", "std::fs"),
            ("use std::{fs as f, io};", "std::fs"),
            (
                "use std::process::{exit, Command};",
                "std::process::Command",
            ),
            ("use std::process::Stdio as S;", "std::process::Stdio"),
            (
                "use std::process; fn f() { process::Child::id; }",
                "std::process::Child",
            ),
            (
                "use std::os::unix; fn f() { unix::fs::symlink; }",
                "std::os::*::fs",
            ),
            (
                "use std::os::windows::process::CommandExt;",
                "std::os::*::process",
            ),
            ("use std::process::*;", "std::process::Command"),
            ("use tokio::*;", "tokio::fs"),
            (
                "fn f() { async_process::Command::new(\"x\"); }",
                "async_process",
            ),
        ];
        for (source, rule) in cases {
            assert_eq!(rules(source), vec![rule], "{source}");
        }
    }

    #[test]
    fn every_cfg_branch_and_macro_input() {
        let source = "
            #[cfg(target_os = \"hermit\")]
            fn f() { tokio::process::Command::new(\"x\"); }
            some_macro! { smol::fs::read(x) }
        ";
        assert_eq!(rules(source), vec!["tokio::process", "smol::fs"]);
    }

    /// What the scan reports for `source` in the first file of [`SITES`].
    fn adoption_rules(source: &str) -> Vec<&'static str> {
        scan_site(source, false, Some(&SITES[0]))
            .unwrap()
            .into_iter()
            .map(|f| f.rule)
            .collect()
    }

    const ADOPT: &str = "#[allow(unsafe_code)] fn adopt(fd: RawFd) -> OwnedFd { unsafe { OwnedFd::from_raw_fd(fd) } }";

    #[test]
    fn the_adoption_is_allowed_once_in_its_file_alone() {
        assert_eq!(adoption_rules(ADOPT), Vec::<&str>::new());
        // Anywhere else, it is reported.
        assert_eq!(rules(ADOPT), vec![SUPPRESSION, UNSAFE]);
        // A second one, in its file.
        assert_eq!(
            adoption_rules(&format!("{ADOPT}\n{}", ADOPT.replace("adopt", "again"))),
            vec![SUPPRESSION, UNSAFE, SUPPRESSION, UNSAFE]
        );
        // Another unsafe beside it, or a block that holds more.
        assert_eq!(
            adoption_rules(&format!("{ADOPT}\nfn f() {{ unsafe {{ g() }} }}")),
            vec![UNSAFE]
        );
        assert_eq!(
            adoption_rules(
                "#[allow(unsafe_code)] fn adopt(fd: RawFd) -> OwnedFd { unsafe { g(); OwnedFd::from_raw_fd(fd) } }"
            ),
            vec![SUPPRESSION, UNSAFE]
        );
        // An allow with no adoption.
        assert_eq!(
            adoption_rules("#[allow(unsafe_code)] fn f() {}"),
            vec![SUPPRESSION]
        );
    }

    #[test]
    fn each_site_is_allowed_its_own_block_and_not_another_s() {
        for (i, site) in SITES.iter().enumerate() {
            for (j, other) in SITES.iter().enumerate() {
                let source = format!(
                    "#[allow(unsafe_code)] fn f() {{ unsafe {{ {} }} }}",
                    other.block
                );
                let found = scan_site(&source, false, Some(site)).unwrap();
                assert_eq!(found.is_empty(), i == j, "{}: {source}", site.file);
            }
        }
    }

    #[test]
    fn a_site_s_file_is_named_by_its_path_under_the_root() {
        let root = Path::new("/r");
        for expected in &SITES {
            let found = site(root, &root.join(expected.file)).unwrap();
            assert_eq!(found.file, expected.file);
        }
        assert!(site(root, &root.join("crates/relay-native/src/unix.rs")).is_none());
        assert!(site(root, Path::new(SITES[0].file)).is_none());
    }

    #[test]
    fn the_keyword_unsafe() {
        assert_eq!(rules("unsafe fn f() {}"), vec![UNSAFE]);
        assert_eq!(rules("fn f() { unsafe {} }"), vec![UNSAFE]);
        assert_eq!(rules("fn r#unsafe() {}"), Vec::<&str>::new());
    }

    #[test]
    fn the_sockets_in_relay_core_only() {
        let core = |source: &str| -> Vec<&str> {
            scan(source, true).unwrap().iter().map(|f| f.rule).collect()
        };
        assert_eq!(core("use tokio::net::TcpStream;"), vec!["tokio::net"]);
        assert_eq!(
            core("fn f() { std::net::UdpSocket::bind(a); }"),
            vec!["std::net::UdpSocket"]
        );
        assert_eq!(core("use std::net::*;"), vec!["std::net::TcpStream"]);
        assert_eq!(
            core("use std::net::{IpAddr, SocketAddr};"),
            Vec::<&str>::new()
        );
        assert_eq!(
            scan("use tokio::net::TcpListener;", false).unwrap(),
            Vec::new()
        );
    }

    #[test]
    fn a_feature_gate_in_relay_core_only() {
        let gate = "#![feature(never_type)]";
        let cfg_attr = "#![cfg_attr(test, feature(test))]";
        assert_eq!(scan(gate, true).unwrap()[0].rule, FEATURE_GATE);
        assert_eq!(scan(cfg_attr, true).unwrap()[0].rule, FEATURE_GATE);
        assert_eq!(scan(gate, false).unwrap(), Vec::new());
        assert_eq!(scan("#![cfg(feature = \"x\")]", true).unwrap(), Vec::new());
    }

    #[test]
    fn a_lint_suppression() {
        for source in [
            "#[allow(clippy::disallowed_methods, clippy::unwrap_used)] fn f() {}",
            "#[expect(clippy::panic)] fn f() {}",
            "#![allow(clippy::pedantic)]",
            "#![cfg_attr(test, allow(clippy::unwrap_used))]",
            "#[cfg_attr(target_os = \"hermit\", expect(clippy::disallowed_types))] fn f() {}",
            "#[allow(warnings)] fn f() {}",
            "#[allow(unsafe_code)] fn f() {}",
            "#[allow(reason = \"x\", clippy::todo)] fn f() {}",
            "#[clippy::msrv = \"1.100\"] fn f() {}",
            "#![cfg_attr(all(), clippy::msrv = \"1.100\")]",
            "mod m { #[allow(clippy::expect_used)] fn f() {} }",
            "#[r#allow(clippy::unwrap_used)] fn f() {}",
            "#[cfg_attr(test, r#expect(r#clippy::panic))] fn f() {}",
            "macro_rules! m { ($a:meta) => { #[$a] fn f() {} } } m!(allow(clippy::unwrap_used));",
            "#[cfg(not(clippy))] fn f() {}",
            "#[cfg(all(unix, not(r#clippy)))] fn f() {}",
            "#[cfg_attr(clippy, path = \"a.rs\")] mod a;",
            "m! { #[cfg(not(clippy))] fn f() {} }",
        ] {
            assert_eq!(rules(source), vec![SUPPRESSION], "{source}");
        }
        for source in [
            "#[allow(dead_code)] fn f() {}",
            "#[deny(clippy::unwrap_used)] fn f() {}",
            "#[forbid(unsafe_code)] fn f() {}",
            "/// allow(clippy::unwrap_used) in a doc comment\nfn f() {}",
            "#[doc = \"#[allow(clippy::panic)]\"] fn f() {}",
            "#[cfg(feature = \"clippy\")] fn f() {}",
            "fn f() -> bool { cfg!(clippy) }",
            "#[cfg(test)] fn f() {}",
        ] {
            assert_eq!(rules(source), Vec::<&str>::new(), "{source}");
        }
    }

    #[test]
    fn the_init_may_use_files_processes_and_sockets_and_nothing_else() {
        let root = Path::new("/r");
        let init = |source: &str| -> Vec<&'static str> {
            let path = root.join(pins::INIT).join("src/boot.rs");
            let found = scan_file(root, &path, source, false).unwrap();
            found.into_iter().map(|f| f.rule).collect()
        };
        let uses = "use std::fs::File; use std::process::Command; use std::net::UdpSocket;";
        assert_eq!(init(uses), Vec::<&str>::new());
        assert_eq!(init("fn f() { unsafe {} }"), vec![UNSAFE]);
        assert_eq!(init("#![feature(never_type)]"), vec![FEATURE_GATE]);
        assert_eq!(init("#[allow(clippy::panic)] fn f() {}"), vec![SUPPRESSION]);
        let relay = root.join("crates/relay-native/src/main.rs");
        assert_eq!(scan_file(root, &relay, uses, false).unwrap().len(), 2);
    }

    #[test]
    fn the_line_is_reported() {
        let found = scan("\n\nuse std::fs;\n", false).unwrap();
        assert_eq!(found[0].line, 3);
    }
}
