//! `cargo xtask unikernel build [-arch x86_64|aarch64]`: the unikernel's
//! image, two files under `target/unikernel/<arch>/`:
//!
//! - `loader`, the carried hermit-loader, which qemu starts as a kernel and
//!   which starts `relay`;
//! - `relay`, relay-hermit linked with the carried Hermit kernel.
//!
//! The loader and the kernel are built by their own repositories' xtasks,
//! from checkouts under `target/unikernel/src/` at the commits pins.toml
//! names and no others, each with its committed lock file. The kernel is
//! linked with rustc flags: the `hermit` crate, which would build it from a
//! build script, is a git source (docs/invariants.md).
//!
//! The image is not reproducible: the kernel holds the time of its build.

use std::path::{Path, PathBuf};

use crate::Result;
use crate::cmd::Cmd;
use crate::gate::{AARCH64_HERMIT_RUSTFLAGS, Channel};
use crate::pins::{Fork, Pins};

/// An architecture the image is built for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    X86_64,
    Aarch64,
}

impl Arch {
    /// The architecture `name` names.
    pub fn named(name: &str) -> Option<Self> {
        [Self::X86_64, Self::Aarch64]
            .into_iter()
            .find(|arch| arch.name() == name)
    }

    fn host() -> Result<Self> {
        let arch = std::env::consts::ARCH;
        Self::named(arch).ok_or_else(|| {
            format!("no unikernel for the host's architecture {arch}: give -arch x86_64 or -arch aarch64")
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
        }
    }

    /// The loader's target: what qemu's `-kernel` boots on each.
    fn loader(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64-multiboot",
            Self::Aarch64 => "aarch64-elf",
        }
    }

    /// The kernel's features, in place of its defaults.
    fn features(self) -> String {
        let fsgsbase = match self {
            Self::X86_64 => " fsgsbase",
            Self::Aarch64 => "",
        };
        format!("{FEATURES}{fsgsbase}")
    }
}

/// The kernel features both architectures have: PCI and its virtio network
/// and entropy devices, the packet socket for the build link, and TCP and
/// UDP with static addresses (no `dhcpv4`).
const FEATURES: &str = "acpi pci kernel-stack virtio-net net-packet virtio-rng tcp udp";

/// Builds the image for `arch`, by default the host's.
pub fn build(root: &Path, arch: Option<Arch>) -> Result {
    let arch = arch.map_or_else(Arch::host, Ok)?;
    // As the native build's (`relay::stage`): relay-core reads RELAY_VERSION
    // as it compiles, and it is refused here first when it is no version.
    let version = crate::release::version()?;
    println!("unikernel: relay-hermit as version {version}");
    let pins = Pins::load(root)?;
    Channel {
        what: "Hermit channel",
        name: &pins.hermit,
        components: &["rust-src", "llvm-tools"],
    }
    .require(root)?;
    Channel {
        what: "Hermit loader's channel",
        name: &pins.hermit_loader,
        components: &["rust-src", "llvm-tools"],
    }
    .require(root)?;

    let sources = root.join("target/unikernel/src");
    let loader = loader(pins.fork("hermit-loader")?, &sources, &pins, arch)?;
    let kernel = kernel(pins.fork("hermit-kernel")?, &sources, &pins, arch)?;
    let relay = relay(root, &pins, arch, &kernel)?;

    let out = dir(root, arch);
    std::fs::create_dir_all(&out).map_err(|e| format!("cannot create {}: {e}", out.display()))?;
    for (built, name) in [(loader, "loader"), (relay, "relay")] {
        let to = out.join(name);
        std::fs::copy(&built, &to)
            .map_err(|e| format!("cannot copy {} to {}: {e}", built.display(), to.display()))?;
        println!("unikernel: {}", to.display());
    }
    Ok(())
}

/// Where the image of `arch` is written.
pub fn dir(root: &Path, arch: Arch) -> PathBuf {
    root.join("target/unikernel").join(arch.name())
}

fn loader(fork: &Fork, sources: &Path, pins: &Pins, arch: Arch) -> Result<PathBuf> {
    let source = checkout(fork, sources)?;
    clean(Cmd::cargo_on(&pins.hermit_loader, &source))
        // At its default level it prints the command line, which holds the
        // claim token, to the console.
        .env("LOADER_LOG", "warn")
        .args(["xtask", "build", "--release", "--target", arch.loader()])
        .run()?;
    unchanged(fork, &source)?;
    Ok(source.join(format!("target/release/hermit-loader-{}", arch.loader())))
}

fn kernel(fork: &Fork, sources: &Path, pins: &Pins, arch: Arch) -> Result<PathBuf> {
    let source = checkout(fork, sources)?;
    clean(Cmd::cargo_on(&pins.hermit, &source))
        // As the loader's.
        .env("HERMIT_LOG_LEVEL_FILTER", "warn")
        .args(["xtask", "build", "--release", "--arch", arch.name()])
        .args(["--no-default-features", "--features", &arch.features()])
        .run()?;
    unchanged(fork, &source)?;
    Ok(source
        .join("target")
        .join(arch.name())
        .join("release/libhermit.a"))
}

fn relay(root: &Path, pins: &Pins, arch: Arch, kernel: &Path) -> Result<PathBuf> {
    let triple = format!("{}-unknown-hermit", arch.name());
    let target_dir = root.join("target/unikernel/relay");
    let mut cmd = clean(Cmd::cargo_on(&pins.hermit, root));
    if arch == Arch::Aarch64 {
        let (key, value) = AARCH64_HERMIT_RUSTFLAGS;
        cmd = cmd.env(key, value);
    }
    cmd.args(["rustc", "--locked", "--release", "--package"])
        .args(["relay-hermit", "--target", &triple])
        .args(["-Zbuild-std=std,panic_abort", "--target-dir"])
        .args([&target_dir])
        // Of the binary alone.
        .args(["--"])
        .args(kernel_flags(kernel)?)
        .run()?;
    Ok(target_dir.join(triple).join("release/relay-hermit"))
}

/// The rustc flags that link the binary with `kernel`, which defines its
/// undefined symbols, the system calls, and whose `_start` is the image's
/// entry.
///
/// cargo compares a unit's flags to tell whether to build it again, and does
/// not look at a file that a link argument names. The library is at the same
/// path whatever commit it was built from, so the flags carry its content
/// too, as metadata that only goes into symbol names: without it, a kernel
/// that changed leaves the image linked with the previous one.
fn kernel_flags(kernel: &Path) -> Result<[String; 2]> {
    let path = kernel.display().to_string();
    // git, which the checkouts need anyway: macOS may have no sha256sum.
    let content = git(Path::new("."), &["hash-object", "--no-filters", &path])?;
    Ok([
        format!("-Clink-arg={path}"),
        format!("-Cmetadata={}", content.trim()),
    ])
}

/// `cmd` without what the caller's environment would build in: the kernel
/// and the loader take their logging and, for want of a command line, the
/// addresses (`HERMIT_IP` and its like) from the environment they are
/// compiled in, and cargo its flags and directories. `RELAY_VERSION` stays:
/// it is meant to be built in, as the version of the relay's start line.
fn clean(cmd: Cmd) -> Cmd {
    cmd.without_env(builds_in)
}

/// Whether the variable `name` changes what is built.
fn builds_in(name: &str) -> bool {
    name.starts_with("HERMIT_")
        || matches!(
            name,
            "LOADER_LOG"
                | "NO_COLOR"
                | "RUSTFLAGS"
                | "CARGO_ENCODED_RUSTFLAGS"
                | "CARGO_BUILD_RUSTFLAGS"
                | "CARGO_BUILD_TARGET"
                | "CARGO_BUILD_TARGET_DIR"
                | "CARGO_TARGET_DIR"
        )
}

/// `fork`'s working tree under `sources`, at the commit pins.toml names, and
/// as that commit has it.
fn checkout(fork: &Fork, sources: &Path) -> Result<PathBuf> {
    let dir = sources.join(&fork.name);
    if !dir.join(".git").exists() {
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        git(&dir, &["init", "--quiet"])?;
    }
    if head(&dir).as_deref() != Some(fork.commit.as_str()) {
        git(
            &dir,
            &[
                "fetch",
                "--quiet",
                "--depth",
                "1",
                &fork.repository,
                &fork.commit,
            ],
        )?;
        git(&dir, &["checkout", "--quiet", "--detach", &fork.commit])?;
    }
    unchanged(fork, &dir)?;
    println!("unikernel: {} at {}", fork.name, fork.commit);
    Ok(dir)
}

/// The commit `dir` is at, when it is at one.
fn head(dir: &Path) -> Option<String> {
    git(dir, &["rev-parse", "--verify", "--quiet", "HEAD"])
        .ok()
        .map(|head| head.trim().to_owned())
}

/// Fails unless `dir` is at `fork`'s commit with nothing changed, the lock
/// file included: before a build, since what is built must be what the pin
/// names, and after it, since the forks' xtasks do not tell cargo `--locked`.
fn unchanged(fork: &Fork, dir: &Path) -> Result {
    let found = head(dir);
    if found.as_deref() != Some(fork.commit.as_str()) {
        return Err(format!(
            "{} is at {}, and pins.toml's [forks.{}] names {}",
            dir.display(),
            found.as_deref().unwrap_or("no commit"),
            fork.name,
            fork.commit
        ));
    }
    let changed = git(dir, &["status", "--porcelain"])?;
    if !changed.is_empty() {
        return Err(format!(
            "{} differs from the commit pins.toml names, in:\n{changed}remove the directory, and it is fetched again",
            dir.display()
        ));
    }
    Ok(())
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    Cmd::new("git", dir).args(args).read()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A repository with two commits, and their names.
    fn repository(dir: &Path) -> [String; 2] {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "--quiet"]).unwrap();
        ["one", "two"].map(|text| {
            std::fs::write(dir.join("Cargo.lock"), text).unwrap();
            git(dir, &["add", "."]).unwrap();
            let who = ["-c", "user.name=xtask", "-c", "user.email=xtask@invalid"];
            let commit = ["commit", "--quiet", "--no-gpg-sign", "-m", text];
            git(dir, &[&who[..], &commit[..]].concat()).unwrap();
            head(dir).unwrap()
        })
    }

    #[test]
    fn a_fork_is_built_at_its_pinned_commit_alone() {
        let scratch = std::env::temp_dir().join(format!("xtask-unikernel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        let repository_dir = scratch.join("remote");
        let [first, second] = repository(&repository_dir);
        let at = |commit: &str| Fork {
            name: "hermit-kernel".into(),
            repository: repository_dir.display().to_string(),
            tag: String::new(),
            commit: commit.into(),
        };
        let sources = scratch.join("src");

        // The pinned commit, not the branch's newest; and the pin's new one
        // once it moves.
        let dir = checkout(&at(&first), &sources).unwrap();
        assert_eq!(head(&dir), Some(first.clone()));
        checkout(&at(&second), &sources).unwrap();
        assert_eq!(head(&dir), Some(second.clone()));

        // A commit the repository does not have.
        let missing = "0123456789abcdef0123456789abcdef01234567";
        assert!(checkout(&at(missing), &sources).is_err());
        // Another commit than the pinned one.
        let refused = unchanged(&at(&first), &dir).unwrap_err();
        assert!(refused.contains(&second), "{refused}");
        // The pinned one with a file changed.
        std::fs::write(dir.join("Cargo.lock"), "three").unwrap();
        let refused = checkout(&at(&second), &sources).unwrap_err();
        assert!(refused.contains("Cargo.lock"), "{refused}");

        std::fs::remove_dir_all(&scratch).unwrap();
    }

    /// cargo links again only when a flag changes: a kernel built anew at the
    /// same path has to change one, and the same kernel none.
    #[test]
    fn a_kernel_that_changed_is_linked_again() {
        let kernel = std::env::temp_dir().join(format!("xtask-libhermit-{}", std::process::id()));
        let flags = |content: &str| {
            std::fs::write(&kernel, content).unwrap();
            kernel_flags(&kernel).unwrap()
        };
        let first = flags("one");
        assert_eq!(flags("one"), first);
        assert_ne!(flags("two"), first);
        std::fs::remove_file(&kernel).unwrap();
    }

    #[test]
    fn nothing_the_caller_sets_is_built_in() {
        for name in [
            "HERMIT_IP",
            "HERMIT_RAW_MAC",
            "HERMIT_LOG_LEVEL_FILTER",
            "LOADER_LOG",
            "RUSTFLAGS",
        ] {
            assert!(builds_in(name), "{name}");
        }
        // RELAY_VERSION is the relay's version, which its start line gives:
        // dropped, a unikernel built with one would call itself `dev`.
        for name in [
            "PATH",
            "HTTPS_PROXY",
            "CARGO_HOME",
            "RUSTUP_TOOLCHAIN",
            "RELAY_VERSION",
        ] {
            assert!(!builds_in(name), "{name}");
        }
    }
}
