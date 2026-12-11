//! The relay as the conformance targets run it: relay-native built as a
//! static release binary for the host's musl triple, staged at
//! `target/conformance/relay`, and the OCI image that holds only it.
//!
//! Before the suites run, the staged binary goes through each launch
//! refusal of FORM-29 ([`smoke`]): the relay crates cannot spawn a process,
//! and the relay-release-forms launch cases need host mode.

use std::net::TcpListener;
use std::path::Path;
use std::process::Command;

use crate::Result;
use crate::cmd::Cmd;

/// The host's musl triple.
fn triple() -> Result<String> {
    match std::env::consts::ARCH {
        arch @ ("x86_64" | "aarch64") => Ok(format!("{arch}-unknown-linux-musl")),
        other => Err(format!(
            "no musl target for the host's architecture {other}"
        )),
    }
}

/// Builds relay-native for the host's musl triple, checks that it is
/// static, and stages it at `target/conformance/relay`.
pub fn stage(root: &Path) -> Result {
    let triple = triple()?;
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
    if let Some(problem) = not_static(&bytes) {
        return Err(format!("{}: {problem}", built.display()));
    }
    let staged = root.join("target/conformance/relay");
    std::fs::create_dir_all(root.join("target/conformance"))
        .map_err(|e| format!("cannot create target/conformance: {e}"))?;
    std::fs::copy(&built, &staged)
        .map_err(|e| format!("cannot stage {}: {e}", staged.display()))?;
    println!("conformance: staged {} (static)", staged.display());
    smoke(&staged)
}

/// A launch the relay must refuse: its arguments, its claim token (`None`
/// leaves `WARDEN_CLAIM_TOKEN` unset), and a line its refusal must hold.
/// `{claim}` in an argument is a claim address this check holds bound.
struct Refusal {
    args: &'static [&'static str],
    token: Option<&'static str>,
    says: &'static str,
}

/// The usage block's first line, which every refusal ends with.
const USAGE: &str = "usage: relay --mode=container --claim-addr=<address>:<port> --build-if=<name>";

const REFUSALS: &[Refusal] = &[
    Refusal {
        args: &["--claim-addr={claim}", "--build-if=eth0"],
        token: Some("tok"),
        says: "relay: --mode is missing: give --mode=container or --mode=vm",
    },
    Refusal {
        args: &["--mode=", "--claim-addr={claim}", "--build-if=eth0"],
        token: Some("tok"),
        says: "relay: --mode= is not a mode this binary runs: give container or vm",
    },
    Refusal {
        args: &["--mode=host", "--claim-addr={claim}", "--fd=3"],
        token: Some("tok"),
        says: "relay: --mode=host: this binary does not run host mode",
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

/// Runs `relay` through each of [`REFUSALS`]: each must exit 2 with its
/// line and the usage on the standard error and nothing on the standard
/// output. The claim address the arguments name is held bound here
/// throughout, so a relay that went on to serve would fail to bind it and
/// exit 1: an exit of 2 shows it refused before listening.
pub fn smoke(relay: &Path) -> Result {
    let held = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("cannot bind a loopback port for the launch check: {e}"))?;
    let claim = held
        .local_addr()
        .map_err(|e| format!("cannot read the launch check's port: {e}"))?
        .to_string();
    let mut problems = Vec::new();
    for refusal in REFUSALS {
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
        } else if !lines.contains(&USAGE) {
            problems.push(format!("`{shown}` wrote no usage: {stderr}"));
        } else if !output.stdout.is_empty() {
            problems.push(format!("`{shown}` wrote to the standard output"));
        }
    }
    drop(held);
    if problems.is_empty() {
        println!(
            "conformance: the relay refused each of {} launches with exit 2",
            REFUSALS.len()
        );
        Ok(())
    } else {
        Err(format!(
            "the launch check (FORM-29):\n  {}",
            problems.join("\n  ")
        ))
    }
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
        .args([format!("VERSION={}", env!("CARGO_PKG_VERSION"))])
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
