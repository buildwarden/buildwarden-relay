//! The relay's contributor tooling, run as `cargo xtask <command>` from
//! anywhere in the workspace. `gate` is the one gate: the loop profile's fast
//! gate and CI's `gate` job run it, and a contributor runs it before pushing.

mod appliance;
mod bench;
mod cmd;
mod conformance;
mod firecracker;
mod fixtures;
mod gate;
mod oci;
mod parity;
mod pins;
mod relay;
mod release;
mod sources;
mod unikernel;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// What every command returns: an error is a message that says what failed
/// and how to fix it.
pub type Result<T = ()> = std::result::Result<T, String>;

const USAGE: &str = "usage: cargo xtask <command>

  gate                  every check below but conformance, then the tests,
                        the Hermit channel's builds and clippy, the musl
                        debug builds and the compile check of xtask for a
                        Mac, stopping at the first failure
  check-pins [--online] hold rust-toolchain.toml and the workflows to
                        pins.toml, and check the workspace's lints, the
                        members, their lints and build scripts, the lock
                        file's path packages and the relay crates'
                        dependencies, the toolchain, clippy and cargo
                        configuration, and parity/'s and bench/'s
                        pins;
                        --online also checks the forks' tags, the Hermit
                        channel against hermit-rs, and the sha256 of each
                        file of the source of the appliance's kernel and
                        of its Hyper-V variant's stub by download
  lint-sources          scan crates/*/src for filesystem, process and unsafe
                        use and for lint suppressions, and the appliance's
                        init's source for the last two
  lint-fixtures         require each lint fixture to fail with its own lint
  appliance build [-arch x86_64|aarch64]
                        the appliance for the host's architecture, or the
                        one given, from the Alpine release pins.toml
                        [appliance] names, to target/appliance/<arch>/
                        {vmlinuz,initramfs,manifest.json}
  appliance build -platform hyperv [-arch x86_64]
                        on Linux: the common x86_64 appliance, then its
                        Hyper-V variant to target/appliance/x86_64-hyperv/
                        {initramfs,BOOTX64.EFI,appliance.vhdx,manifest.json}:
                        appliance/modules-hyperv's modules too, one UKI on
                        pins.toml's systemd-efistub, on a fixed VHDX
  appliance check       hold the host architecture's appliance to its
                        manifest.json, whose sha256 it prints, and boot it
                        in qemu: a DHCP lease and the claim port, the stops
                        with no DHCP server and with no claim token, and the
                        power off when the relay exits; on x86_64, the reset
                        of a stop with no ACPI, so no power-off
  appliance check -platform hyperv
                        on Linux, with qemu and OVMF: hold the Hyper-V
                        variant to its manifest.json, read its disk back,
                        and boot it under UEFI with no VMBus, to its stop at
                        hv_utils and the power off
  appliance check-vz    on a Mac with Apple silicon: hold aarch64's appliance
                        to its manifest.json and boot it under Apple's
                        Virtualization framework, on its NAT: a DHCP lease,
                        and an answer on the claim port over the Mac's
                        network; it needs conformance build's vzrun
  appliance check-firewall
                        the init's firewall against appliance/firewall.nft,
                        as the kernel compiles each, and what it lets
                        through; Linux, as root, with nft and ip
  appliance update      move pins.toml [appliance] to Alpine's latest
                        stable release, and x86_64's efistub to the newest
                        build of systemd-efistub in its branch, each with
                        the files of its source
  appliance check-update <base pins.toml> <head pins.toml> <changed files>
                        whether an update's whole diff is simple: a higher
                        point release of one stable branch, in
                        pins.toml [appliance] alone; <changed files> lists
                        the changed paths, one to a line
  unikernel build [-arch x86_64|aarch64]
                        the unikernel for the host's architecture, or the
                        one given, from the forks pins.toml names, to
                        target/unikernel/<arch>/{loader,relay}
  conformance [build|run [-smoke | -target <name>...]]
                        build: the pinned suites and, where a target of the
                        host's system runs its binary, the static relay for
                        the host's musl triple, with its image when a target
                        needs one, on a Mac vzrun, which starts the vz
                        target's VM, and on Linux on x86_64 the pinned
                        firecracker, which starts the firecracker target's;
                        run: each suite against every target in
                        conformance/targets that needs no appliance or
                        unikernel, as root; -target <name>, repeatable, runs
                        every suite against the targets named instead;
                        -smoke runs the smoke cases against the host
                        architecture's appliance and unikernel; one not
                        built is refused; with neither build nor run, both
  release manifest <dir> [-image <repository>]
                        write <dir>/relay-release.json, the manifest of the
                        relay binaries <dir> holds as relay_linux_amd64 and
                        relay_linux_arm64, one or both, of the appliance
                        of each, when <dir> holds one, as
                        linux-vm_<arch>_kernel, linux-vm_<arch>_initramfs and
                        linux-vm_<arch>_contents.json, of the Hyper-V
                        variant's disk, when <dir> holds one, as
                        hyperv-vm_amd64_disk.vhdx and
                        hyperv-vm_amd64_contents.json, and of the container
                        image of each, when <dir> holds one, as
                        oci-image_<arch>.tar; with -image, each image's entry
                        names it in that repository, <registry>/<path>, by
                        its digest; its version is RELAY_VERSION, which the
                        relay is built with too, or dev
  release check <dir>   run the suites of a release (relay-release-forms and
                        those of its shapes) on the release <dir>, a
                        directory or an https base location; on Linux it
                        boots the release's image for the host's
                        architecture, as root, with qemu, and starts its
                        container image there, with docker
  release check-tag <tag>
                        refuse a tag that may not make a release: its form,
                        its branch, or a specification pinned at a commit
  parity [build|run]    build: the static relay, the Go relay from the
                        buildwarden commit pins.toml names, the parity
                        driver and the metadata schemas; run: the
                        differential run of the two relays, as root; with
                        neither, both
  bench [build|run]     build: every form of the relay and the throughput
                        driver; run: the table of the forms' throughput, as
                        root, on Linux on x86_64 with /dev/kvm, to stdout
                        and target/bench/; with neither, both";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let root = root();
    let result = match args.as_slice() {
        ["gate"] => gate::run(&root),
        ["check-pins"] => pins::check(&root, false),
        ["check-pins", "--online"] => pins::check(&root, true),
        ["lint-sources"] => sources::run(&root),
        ["lint-fixtures"] => fixtures::run(&root),
        ["conformance"] => conformance::build(&root)
            .and_then(|()| conformance::run(&root, &conformance::Select::Default)),
        ["conformance", "build"] => conformance::build(&root),
        ["conformance", "run", flags @ ..] => match conformance::Select::parse(flags) {
            Some(select) => conformance::run(&root, &select),
            None => Err(USAGE.to_string()),
        },
        ["appliance", "build"] => appliance::build(&root, None),
        ["appliance", "build", "-arch", arch] if appliance::ARCHES.contains(arch) => {
            appliance::build(&root, Some(arch))
        }
        ["appliance", "build", "-platform", "hyperv"] => appliance::hyperv::build(&root, None),
        ["appliance", "build", "-platform", "hyperv", "-arch", arch]
        | ["appliance", "build", "-arch", arch, "-platform", "hyperv"]
            if appliance::ARCHES.contains(arch) =>
        {
            appliance::hyperv::build(&root, Some(arch))
        }
        ["appliance", "check"] => appliance::check::run(&root),
        ["appliance", "check", "-platform", "hyperv"] => appliance::hyperv::check(&root),
        ["appliance", "check-vz"] => appliance::check_vz::run(&root),
        ["appliance", "check-firewall"] => appliance::firewall::check(&root),
        ["appliance", "update"] => appliance::update(&root),
        ["appliance", "check-update", base, head, changed] => {
            appliance::check_update_files(Path::new(base), Path::new(head), Path::new(changed))
        }
        ["release", "manifest", dir] => release::write_manifest(&root, Path::new(dir), None),
        ["release", "manifest", dir, "-image", repository] => {
            release::write_manifest(&root, Path::new(dir), Some(repository))
        }
        ["release", "check", source] => release::check(&root, source),
        ["release", "check-tag", tag] => release::check_tag(&root, tag),
        ["unikernel", "build"] => unikernel::build(&root, None),
        ["unikernel", "build", "-arch", arch] => match unikernel::Arch::named(arch) {
            Some(arch) => unikernel::build(&root, Some(arch)),
            None => Err(USAGE.to_string()),
        },
        ["parity"] => parity::build(&root).and_then(|()| parity::run(&root)),
        ["parity", "build"] => parity::build(&root),
        ["parity", "run"] => parity::run(&root),
        ["bench"] => bench::build(&root).and_then(|()| bench::run(&root)),
        ["bench", "build"] => bench::build(&root),
        ["bench", "run"] => bench::run(&root),
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("xtask: {message}");
            ExitCode::FAILURE
        }
    }
}

/// The workspace root: xtask's own directory is one level below it.
fn root() -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .map_or_else(|| manifest_dir.to_path_buf(), Path::to_path_buf)
}
