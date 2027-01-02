//! `cargo xtask lint-sources`: a syntactic scan of every `.rs` file under
//! `crates/*/src/` and of the appliance's init's. Clippy sees only the cfg
//! branches the gate compiles, the host's; this reads the tokens, so it
//! covers every branch and every macro's input for what it scans for. In the
//! relay it fails on a path or `use` of the filesystem and process APIs, and
//! of a socket anywhere but in [`NETWORKING`], the one directory that opens
//! them. The init uses all three, and there it fails on a feature gate. In
//! both it fails on the keyword `unsafe`, on an `allow` or `expect` of a lint
//! the workspace holds, and on a cfg that hides code from clippy. There is no
//! suppression: an exception is a change to the relay's design.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use proc_macro2::{Delimiter, Spacing, TokenStream, TokenTree};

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

/// The one directory of the relay whose files may open a socket: the relay on
/// Linux. It is named by its path, so a directory moved without this constant
/// is held to the rule, not let off it.
pub const NETWORKING: &str = "crates/relay/src/unix";

/// The paths every other relay file may not name besides: the sockets, by the
/// standard library and by each of the relay's dependencies that opens one.
/// Those are in one crate's manifest, so every file could name them all.
const SOCKETS: [(&[&str], &str); 7] = [
    (&["tokio", "net"], "tokio::net"),
    (&["std", "net", "TcpStream"], "std::net::TcpStream"),
    (&["std", "net", "TcpListener"], "std::net::TcpListener"),
    (&["std", "net", "UdpSocket"], "std::net::UdpSocket"),
    (&["std", "os", "*", "net"], "std::os::*::net"),
    (&["nix", "sys", "socket"], "nix::sys::socket"),
    (&["netlink_sys"], "netlink_sys"),
];

/// What the scan reports for the keyword, for a feature gate and for a lint
/// suppression.
pub const UNSAFE: &str = "unsafe";
pub const FEATURE_GATE: &str = "#![feature]";
pub const SUPPRESSION: &str = "lint suppression";

/// The lints an `allow` or `expect` may not name in relay code: every clippy
/// lint, `unsafe_code`, and `warnings`, which would silence what
/// `-D warnings` makes an error.
const HELD_LINTS: [&str; 3] = ["clippy", "unsafe_code", "warnings"];

/// Whose a scanned file is, which decides what it is held to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Code {
    /// The relay's: no filesystem, process or socket.
    Relay,
    /// The relay's in [`NETWORKING`]: no filesystem or process.
    Networking,
    /// The appliance's init's: no feature gate, and the relay's lints.
    Init,
}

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
    for (path, code) in &files {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let shown = path
            .strip_prefix(root)
            .unwrap_or(path)
            .display()
            .to_string();
        for finding in scan(&text, *code).map_err(|e| format!("{shown}: {e}"))? {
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

/// Every `.rs` file under `crates/*/src/` and the init's `src/`, each with
/// whose it is.
pub fn files(root: &Path) -> Result<Vec<(PathBuf, Code)>> {
    let crates = root.join("crates");
    let networking = root.join(NETWORKING);
    let entries =
        std::fs::read_dir(&crates).map_err(|e| format!("cannot read {}: {e}", crates.display()))?;
    let mut relay = Vec::new();
    for entry in entries.filter_map(std::result::Result::ok) {
        let src = entry.path().join("src");
        if src.is_dir() {
            rust_files(&src, &mut relay)?;
        }
    }
    let mut init = Vec::new();
    let src = root.join(pins::INIT).join("src");
    if src.is_dir() {
        rust_files(&src, &mut init)?;
    }
    let mut files: Vec<(PathBuf, Code)> = relay
        .into_iter()
        .map(|path| {
            let code = if path.starts_with(&networking) {
                Code::Networking
            } else {
                Code::Relay
            };
            (path, code)
        })
        .chain(init.into_iter().map(|path| (path, Code::Init)))
        .collect();
    files.sort();
    Ok(files)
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
}

/// Scans one file's source, as `code`'s.
pub fn scan(source: &str, code: Code) -> Result<Vec<Finding>> {
    let stream = TokenStream::from_str(source).map_err(|e| format!("does not tokenize: {e}"))?;
    let mut tokens = Tokens::default();
    walk(stream, code, &mut tokens);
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
                brings_in(&full, code)
            } else {
                banned(&full, code)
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
            if let Some(rule) = banned(&full, code) {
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

/// The patterns banned in a file of `code`'s.
fn patterns(code: Code) -> impl Iterator<Item = &'static (&'static [&'static str], &'static str)> {
    type Patterns = &'static [(&'static [&'static str], &'static str)];
    let (banned, sockets): (Patterns, Patterns) = match code {
        Code::Relay => (&BANNED, &SOCKETS),
        Code::Networking => (&BANNED, &[]),
        Code::Init => (&[], &[]),
    };
    banned.iter().chain(sockets)
}

/// The banned pattern a path starts with.
fn banned(segments: &[String], code: Code) -> Option<&'static str> {
    patterns(code)
        .find(|(pattern, _)| segments.len() >= pattern.len() && matches(pattern, segments))
        .map(|(_, rule)| *rule)
}

/// The banned pattern a glob import of the path brings in: one the path
/// itself starts with, or one under it.
fn brings_in(segments: &[String], code: Code) -> Option<&'static str> {
    banned(segments, code).or_else(|| {
        patterns(code)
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

fn walk(stream: TokenStream, code: Code, out: &mut Tokens) {
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    let mut i = 0;
    while i < trees.len() {
        let tree = &trees[i];
        if let TokenTree::Group(group) = tree {
            walk(group.stream(), code, out);
            i += 1;
            continue;
        }
        if code == Code::Init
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
            out.findings.push(Finding {
                line: line(tree),
                rule: SUPPRESSION,
                text,
            });
        }
        if matches!(tree, TokenTree::Ident(i) if i == "unsafe") {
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
/// `clippy::msrv`, which sets the version clippy lints this item for; or a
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

    fn rules_of(code: Code, source: &str) -> Vec<&'static str> {
        let found = scan(source, code).unwrap();
        found.into_iter().map(|f| f.rule).collect()
    }

    fn rules(source: &str) -> Vec<&'static str> {
        rules_of(Code::Relay, source)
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
            #[cfg(windows)]
            fn f() { tokio::process::Command::new(\"x\"); }
            some_macro! { smol::fs::read(x) }
        ";
        assert_eq!(rules(source), vec!["tokio::process", "smol::fs"]);
    }

    #[test]
    fn the_keyword_unsafe() {
        assert_eq!(rules("unsafe fn f() {}"), vec![UNSAFE]);
        assert_eq!(rules("fn f() { unsafe {} }"), vec![UNSAFE]);
        assert_eq!(rules("fn r#unsafe() {}"), Vec::<&str>::new());
    }

    #[test]
    fn a_socket_outside_the_networking_directory() {
        assert_eq!(rules("use tokio::net::TcpStream;"), vec!["tokio::net"]);
        assert_eq!(
            rules("fn f() { std::net::UdpSocket::bind(a); }"),
            vec!["std::net::UdpSocket"]
        );
        assert_eq!(rules("use std::net::*;"), vec!["std::net::TcpStream"]);
        // Sockets that are neither tokio's nor `std::net`'s: every file of
        // the one crate can name the dependencies its networking directory
        // opens them with.
        let others = [
            (
                "fn f() { nix::sys::socket::socket(a, b, c, d); }",
                "nix::sys::socket",
            ),
            ("use nix::sys::socket::*;", "nix::sys::socket"),
            (
                "use nix::sys; fn f() { sys::socket::socket(a, b, c, d); }",
                "nix::sys::socket",
            ),
            (
                "fn f() { netlink_sys::Socket::new(NETLINK_ROUTE); }",
                "netlink_sys",
            ),
            ("use netlink_sys::Socket;", "netlink_sys"),
            ("use std::os::unix::net::UnixStream;", "std::os::*::net"),
        ];
        for (source, rule) in others {
            assert_eq!(rules(source), vec![rule], "{source}");
            assert_eq!(
                rules_of(Code::Networking, source),
                Vec::<&str>::new(),
                "{source}"
            );
        }
        assert_eq!(
            rules("use std::net::{IpAddr, SocketAddr};"),
            Vec::<&str>::new()
        );
        // In the directory, a socket and nothing more.
        let networking = |source: &str| rules_of(Code::Networking, source);
        assert_eq!(
            networking("use tokio::net::TcpListener;"),
            Vec::<&str>::new()
        );
        assert_eq!(networking("use std::fs;"), vec!["std::fs"]);
        assert_eq!(networking("fn f() { unsafe {} }"), vec![UNSAFE]);
    }

    /// The relay's own tree: its sockets are where [`NETWORKING`] says, and
    /// every other file of the relay is held to the socket rule.
    #[test]
    fn whose_each_file_is() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let files = files(root).unwrap();
        let of = |file: &str| {
            let path = root.join(file);
            files.iter().find(|(p, _)| *p == path).map(|(_, c)| *c)
        };
        assert_eq!(of("crates/relay/src/main.rs"), Some(Code::Relay));
        assert_eq!(of("crates/relay/src/io.rs"), Some(Code::Relay));
        assert_eq!(of("crates/relay/src/unix/net.rs"), Some(Code::Networking));
        assert_eq!(of("appliance/init/src/main.rs"), Some(Code::Init));
        assert_eq!(of("xtask/src/main.rs"), None);
    }

    #[test]
    fn a_lint_suppression() {
        for source in [
            "#[allow(clippy::disallowed_methods, clippy::unwrap_used)] fn f() {}",
            "#[expect(clippy::panic)] fn f() {}",
            "#![allow(clippy::pedantic)]",
            "#![cfg_attr(test, allow(clippy::unwrap_used))]",
            "#[cfg_attr(windows, expect(clippy::disallowed_types))] fn f() {}",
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
        let init = |source: &str| rules_of(Code::Init, source);
        let uses = "use std::fs::File; use std::process::Command; use std::net::UdpSocket;";
        assert_eq!(init(uses), Vec::<&str>::new());
        assert_eq!(rules(uses).len(), 3);
        assert_eq!(init("fn f() { unsafe {} }"), vec![UNSAFE]);
        assert_eq!(init("#![feature(never_type)]"), vec![FEATURE_GATE]);
        assert_eq!(
            init("#![cfg_attr(test, feature(test))]"),
            vec![FEATURE_GATE]
        );
        assert_eq!(init("#![cfg(feature = \"x\")]"), Vec::<&str>::new());
        assert_eq!(init("#[allow(clippy::panic)] fn f() {}"), vec![SUPPRESSION]);
    }

    #[test]
    fn the_line_is_reported() {
        let found = scan("\n\nuse std::fs;\n", Code::Relay).unwrap();
        assert_eq!(found[0].line, 3);
    }
}
