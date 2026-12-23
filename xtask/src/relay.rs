//! The relay as the conformance targets run it: relay-native built as a
//! release binary for the host's triple (on Linux its musl triple, a static
//! binary; on macOS its apple-darwin triple, for host mode), staged at
//! `target/conformance/relay`, and the OCI image that holds only it.
//!
//! Before the suites run, the staged binary goes through each launch
//! refusal of FORM-29 the host's system gives, and host mode's exit 1 for a
//! `--fd` that is not open ([`smoke`]), and its start line must give the
//! version it was built as: the relay crates cannot spawn a process, and
//! the relay-release-forms suite (`release check`) reads neither the words
//! of a refusal nor a line of the log.

use std::net::TcpListener;
use std::path::Path;
use std::process::Command;

use crate::Result;
use crate::cmd::Cmd;

/// The host's triple the relay is staged for: its musl triple on Linux,
/// its apple-darwin triple on macOS.
fn triple() -> Result<String> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", arch @ ("x86_64" | "aarch64")) => Ok(format!("{arch}-unknown-linux-musl")),
        ("macos", "aarch64") => Ok("aarch64-apple-darwin".to_owned()),
        (os, arch) => Err(format!(
            "no relay target for the host's system {os} on {arch}: the relay is staged on Linux (x86_64, aarch64) and on macOS (aarch64)"
        )),
    }
}

/// The bytes of `package`'s static binary for Linux on `arch`, built for its
/// musl triple in `profile`: relay-native in `release` is what a release
/// publishes. For the host's own triple it is linked as cargo links it, and
/// for another, and on macOS, by the toolchain's rust-lld, so no
/// cross-linker is needed.
pub fn static_binary(root: &Path, arch: &str, package: &str, profile: &str) -> Result<Vec<u8>> {
    let triple = format!("{arch}-unknown-linux-musl");
    // relay-core reads RELAY_VERSION as it compiles: refused here first when
    // it is no version.
    crate::release::version()?;
    let mut build = Cmd::cargo(root);
    if self::triple().ok().as_deref() != Some(&triple) {
        build = build.env(&crate::gate::linker_variable(&triple), "rust-lld");
    }
    build
        .args(["build", "--locked", "--profile", profile, "-p", package])
        .args(["--target", &triple])
        .run()
        .map_err(|e| format!("{e}: `rustup target add {triple}` installs the target"))?;
    let name = if package == "relay-native" {
        "relay"
    } else {
        package
    };
    let binary = root.join("target").join(&triple).join(profile).join(name);
    let bytes =
        std::fs::read(&binary).map_err(|e| format!("cannot read {}: {e}", binary.display()))?;
    match not_static(&bytes) {
        Some(problem) => Err(format!("{}: {problem}", binary.display())),
        None => Ok(bytes),
    }
}

/// Builds relay-native for the host's triple, checks on Linux that it is
/// static, and stages it at `target/conformance/relay`.
pub fn stage(root: &Path) -> Result {
    let triple = triple()?;
    let version = crate::release::version()?;
    Cmd::cargo(root)
        .args([
            "build",
            "--locked",
            "--release",
            "-p",
            "relay-native",
            "--target",
        ])
        .args([&triple])
        .run()
        .map_err(|e| format!("{e}: `rustup target add {triple}` installs the target"))?;
    let built = root.join("target").join(&triple).join("release/relay");
    let bytes =
        std::fs::read(&built).map_err(|e| format!("cannot read {}: {e}", built.display()))?;
    let linux = std::env::consts::OS == "linux";
    if linux && let Some(problem) = not_static(&bytes) {
        return Err(format!("{}: {problem}", built.display()));
    }
    let staged = root.join("target/conformance/relay");
    std::fs::create_dir_all(root.join("target/conformance"))
        .map_err(|e| format!("cannot create target/conformance: {e}"))?;
    std::fs::copy(&built, &staged)
        .map_err(|e| format!("cannot stage {}: {e}", staged.display()))?;
    let kind = if linux { " (static)" } else { "" };
    println!("conformance: staged {}{kind}", staged.display());
    smoke(&staged, &version)
}

/// A launch the relay must refuse: its arguments, its claim token (`None`
/// leaves `WARDEN_CLAIM_TOKEN` unset), and a line its refusal must hold.
/// `{claim}` in an argument is a claim address this check holds bound.
struct Refusal {
    args: &'static [&'static str],
    token: Option<&'static str>,
    says: &'static str,
}

/// The usage block's first line on Linux, which every refusal ends with.
const LINUX_USAGE: &str =
    "usage: relay --mode=container --claim-addr=<address>:<port> --build-if=<name>";

/// The usage block's first line on macOS, host mode's alone.
const MACOS_USAGE: &str = "usage: relay --mode=host --claim-addr=<address>:<port> --fd=<n>";

/// The refusals of host mode's launch, on both systems.
const HOST_REFUSALS: &[Refusal] = &[
    Refusal {
        args: &["--mode=host", "--claim-addr={claim}"],
        token: Some("tok"),
        says: "relay: --fd is missing: host mode takes the build link's frame descriptor",
    },
    Refusal {
        args: &["--mode=host", "--claim-addr={claim}", "--fd=2"],
        token: Some("tok"),
        says: "relay: --fd=2 is not a descriptor number from 3 to 2147483647",
    },
    Refusal {
        args: &[
            "--mode=host",
            "--claim-addr={claim}",
            "--fd=3",
            "--build-if=eth0",
        ],
        token: Some("tok"),
        says: "relay: --build-if is taken in vm and container mode only",
    },
    Refusal {
        args: &["--mode=host", "--fd=3"],
        token: Some("tok"),
        says: "relay: --claim-addr is missing: give --claim-addr=<address>:<port>",
    },
    Refusal {
        args: &["--mode=host", "--claim-addr={claim}", "--fd=3"],
        token: None,
        says: "relay: WARDEN_CLAIM_TOKEN is not set: the launcher gives the claim token in it",
    },
];

/// The refusals of macOS's launch besides host mode's.
const MACOS_REFUSALS: &[Refusal] = &[
    Refusal {
        args: &["--claim-addr={claim}", "--fd=3"],
        token: Some("tok"),
        says: "relay: --mode is missing: give --mode=host",
    },
    Refusal {
        args: &["--mode=vm", "--claim-addr={claim}", "--fd=3"],
        token: Some("tok"),
        says: "relay: --mode=vm is not a mode this binary runs: give host",
    },
];

/// The refusals of Linux's launch besides host mode's.
const LINUX_REFUSALS: &[Refusal] = &[
    Refusal {
        args: &["--claim-addr={claim}", "--build-if=eth0"],
        token: Some("tok"),
        says: "relay: --mode is missing: give --mode=container, --mode=host or --mode=vm",
    },
    Refusal {
        args: &["--mode=", "--claim-addr={claim}", "--build-if=eth0"],
        token: Some("tok"),
        says: "relay: --mode= is not a mode this binary runs: give container, host or vm",
    },
    Refusal {
        args: &["--mode=vm", "--build-if=eth0"],
        token: Some("tok"),
        says: "relay: --claim-addr is missing: give --claim-addr=<address>:<port>",
    },
    Refusal {
        args: &["--mode=vm", "--claim-addr=relay:8301", "--build-if=eth0"],
        token: Some("tok"),
        says: "relay: --claim-addr=relay:8301 is not <address>:<port> with a port from 1 to 65535",
    },
    Refusal {
        args: &["--mode=container", "--claim-addr={claim}"],
        token: Some("tok"),
        says: "relay: --build-if is missing: container mode takes the build link's interface name",
    },
    Refusal {
        args: &["--mode=vm", "--claim-addr={claim}", "--build-if="],
        token: Some("tok"),
        says: "relay: --build-if= is not an interface name",
    },
    Refusal {
        args: &[
            "--mode=vm",
            "--claim-addr={claim}",
            "--build-if=eth0",
            "--fd=3",
        ],
        token: Some("tok"),
        says: "relay: --fd is taken in host mode only",
    },
    Refusal {
        args: &["--mode=vm", "--claim-addr={claim}", "--build-if=eth0"],
        token: None,
        says: "relay: WARDEN_CLAIM_TOKEN is not set: the launcher gives the claim token in it",
    },
    Refusal {
        args: &[
            "--mode=container",
            "--claim-addr={claim}",
            "--build-if=eth0",
        ],
        token: Some(""),
        says: "relay: WARDEN_CLAIM_TOKEN is empty",
    },
    Refusal {
        args: &[
            "--mode=container",
            "--claim-addr={claim}",
            "--build-if=eth0",
        ],
        token: Some("a token"),
        says: "relay: WARDEN_CLAIM_TOKEN holds characters a bearer token may not",
    },
];

/// Runs `relay` through each refusal of the host's system and of host
/// mode ([`HOST_REFUSALS`]): each must exit 2 with its
/// line and the usage on the standard error and nothing on the standard
/// output. The claim address the arguments name is held bound here
/// throughout, so a relay that went on to serve would fail to bind it and
/// exit 1: an exit of 2 shows it refused before listening. Then host mode
/// with a descriptor that is not open: exit 1, with the frame socket's
/// line, the one start failure checked without a build link. Last, a start
/// with every value, whose line must give `version` ([`start_log`]).
pub fn smoke(relay: &Path, version: &str) -> Result {
    let (own, usage) = if std::env::consts::OS == "macos" {
        (MACOS_REFUSALS, MACOS_USAGE)
    } else {
        (LINUX_REFUSALS, LINUX_USAGE)
    };
    let refusals: Vec<&Refusal> = own.iter().chain(HOST_REFUSALS).collect();
    let held = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("cannot bind a loopback port for the launch check: {e}"))?;
    let claim = held
        .local_addr()
        .map_err(|e| format!("cannot read the launch check's port: {e}"))?
        .to_string();
    let mut problems = Vec::new();
    for refusal in &refusals {
        let args: Vec<String> = refusal
            .args
            .iter()
            .map(|a| a.replace("{claim}", &claim))
            .collect();
        let mut command = Command::new(relay);
        command.args(&args).env_clear();
        if let Some(token) = refusal.token {
            command.env("WARDEN_CLAIM_TOKEN", token);
        }
        let shown = format!("relay {}", args.join(" "));
        let output = command
            .output()
            .map_err(|e| format!("cannot run {}: {e}", relay.display()))?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        let lines: Vec<&str> = stderr.lines().collect();
        if output.status.code() != Some(2) {
            problems.push(format!("`{shown}` exited {}, not 2", output.status));
        } else if !lines.contains(&refusal.says) {
            problems.push(format!(
                "`{shown}` did not say {:?}: {stderr}",
                refusal.says
            ));
        } else if !lines.contains(&usage) {
            problems.push(format!("`{shown}` wrote no usage: {stderr}"));
        } else if !output.stdout.is_empty() {
            problems.push(format!("`{shown}` wrote to the standard output"));
        }
    }
    // Host mode's descriptor check at start: arguments it accepts, and a
    // descriptor no process has open (above any RLIMIT_NOFILE), so the
    // relay exits 1 with its line before it listens (docs/running.md).
    let fd = "2147483647";
    let args = [
        "--mode=host".to_owned(),
        format!("--claim-addr={claim}"),
        format!("--fd={fd}"),
    ];
    let shown = format!("relay {}", args.join(" "));
    let output = Command::new(relay)
        .args(&args)
        .env_clear()
        .env("WARDEN_CLAIM_TOKEN", "tok")
        .output()
        .map_err(|e| format!("cannot run {}: {e}", relay.display()))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let says = format!(
        "relay: --fd={fd} is not a datagram socket: host mode takes the build link's frame socket (it is not open)"
    );
    if output.status.code() != Some(1) {
        problems.push(format!("`{shown}` exited {}, not 1", output.status));
    } else if !stderr.lines().any(|line| line == says) {
        problems.push(format!("`{shown}` did not say {says:?}: {stderr}"));
    } else if !output.stdout.is_empty() {
        problems.push(format!("`{shown}` wrote to the standard output"));
    }
    // The version of the staged bytes, which a release publishes.
    let log = start_log(relay, &claim)?;
    let says = format!(" INFO relay {version} started: mode host, ");
    if !log.contains(&says) {
        problems.push(format!("a start did not log {says:?}: {log}"));
    }
    drop(held);
    if problems.is_empty() {
        println!(
            "conformance: the relay {version} refused each of {} launches with exit 2, and a closed --fd with exit 1",
            refusals.len()
        );
        Ok(())
    } else {
        Err(format!(
            "the launch check (FORM-29):\n  {}",
            problems.join("\n  ")
        ))
    }
}

/// What `relay` logs when it starts in host mode with every value good but a
/// claim address already bound, `claim`: its start line, then the bind's
/// failure, which ends it. Its descriptor 3 must be a frame socket, which a
/// child only gets as its standard input here; `sh` moves it.
#[cfg(unix)]
fn start_log(relay: &Path, claim: &str) -> Result<String> {
    let (ours, relays) = std::os::unix::net::UnixDatagram::pair()
        .map_err(|e| format!("cannot make a frame socket for the launch check: {e}"))?;
    let output = Command::new("sh")
        .args(["-c", "exec \"$0\" \"$@\" 3<&0 </dev/null"])
        .arg(relay)
        .args(["--mode=host", &format!("--claim-addr={claim}"), "--fd=3"])
        .env("WARDEN_CLAIM_TOKEN", "tok")
        .stdin(std::os::fd::OwnedFd::from(relays))
        .output()
        .map_err(|e| format!("cannot run {}: {e}", relay.display()))?;
    drop(ours);
    Ok(String::from_utf8_lossy(&output.stderr).into_owned())
}

/// No relay is staged on a system without frame sockets ([`triple`]).
#[cfg(not(unix))]
fn start_log(relay: &Path, _claim: &str) -> Result<String> {
    Err(format!("{} does not run here", relay.display()))
}

/// Builds the image `tag` from the staged binary: `FROM scratch`, `/relay`
/// alone, mode 0555 and owned by 0:0, run as 65532:65532.
pub fn image(root: &Path, tag: &str) -> Result {
    let context = root.join("target/conformance");
    let revision = Cmd::new("git", root)
        .args(["rev-parse", "HEAD"])
        .read()
        .map(|r| r.trim().to_owned())
        .unwrap_or_default();
    Cmd::new("docker", &context)
        .args(["build", "--file"])
        .args([root.join("image/Dockerfile").as_os_str()])
        .args(["--tag", tag, "--build-arg"])
        .args([format!("REVISION={revision}")])
        .args(["--build-arg"])
        .args([format!("VERSION={}", crate::release::version()?)])
        .args(["."])
        .run()
        .map_err(|e| format!("{e}: the image {tag} does not build"))?;
    println!("conformance: built the image {tag}");
    Ok(())
}

/// Why an ELF file is not a static executable, if it is not: it names an
/// interpreter (`PT_INTERP`) or a shared library (`DT_NEEDED`), or it is
/// not a 64-bit little-endian ELF file.
pub fn not_static(elf: &[u8]) -> Option<String> {
    const PT_DYNAMIC: u32 = 2;
    const PT_INTERP: u32 = 3;
    const DT_NULL: u64 = 0;
    const DT_NEEDED: u64 = 1;
    let u16_at = |at: usize| {
        elf.get(at..at + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    };
    let u32_at = |at: usize| {
        elf.get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let u64_at = |at: usize| {
        elf.get(at..at + 8).map(|b| {
            let mut a = [0; 8];
            a.copy_from_slice(b);
            u64::from_le_bytes(a)
        })
    };
    if elf.get(..6) != Some(&[0x7f, b'E', b'L', b'F', 2, 1][..]) {
        return Some("not a 64-bit little-endian ELF file".into());
    }
    let (Some(phoff), Some(phentsize), Some(phnum)) = (u64_at(0x20), u16_at(0x36), u16_at(0x38))
    else {
        return Some("its ELF header is cut short".into());
    };
    let phoff = usize::try_from(phoff).unwrap_or(usize::MAX);
    for i in 0..usize::from(phnum) {
        let at = phoff.saturating_add(i * usize::from(phentsize));
        let Some(kind) = u32_at(at) else {
            return Some("its program headers are cut short".into());
        };
        if kind == PT_INTERP {
            return Some("it names an interpreter (PT_INTERP): it is not static".into());
        }
        if kind == PT_DYNAMIC {
            let (Some(offset), Some(size)) = (u64_at(at + 8), u64_at(at + 32)) else {
                return Some("its dynamic segment's header is cut short".into());
            };
            let offset = usize::try_from(offset).unwrap_or(usize::MAX);
            let size = usize::try_from(size).unwrap_or(0);
            for entry in (offset..offset.saturating_add(size)).step_by(16) {
                match u64_at(entry) {
                    Some(DT_NEEDED) => {
                        return Some(
                            "it needs a shared library (DT_NEEDED): it is not static".into(),
                        );
                    }
                    Some(DT_NULL) | None => break,
                    Some(_) => {}
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::not_static;

    #[test]
    fn this_test_binary_is_judged_and_non_elf_is_refused() {
        assert_eq!(
            not_static(b"#!/bin/sh\n"),
            Some("not a 64-bit little-endian ELF file".into())
        );
        // The test binary is built for the host's gnu triple: dynamic.
        let me = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        if cfg!(all(
            target_os = "linux",
            target_env = "gnu",
            target_endian = "little"
        )) {
            assert!(not_static(&me).is_some());
        }
    }
}
