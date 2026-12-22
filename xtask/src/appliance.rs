//! `cargo xtask appliance`: the relay's Linux appliance for qemu, one per
//! architecture, a kernel and one initramfs that qemu boots directly
//! (appliance/, docs/running.md "The appliance").
//!
//! `appliance build` (Linux, network) fetches the inputs pins.toml's
//! `[appliance.<arch>]` names for the host's architecture into
//! `target/appliance/cache`, checks each against its sha256 before use,
//! takes the kernel and its modules from Alpine's netboot tarball and the
//! base from its minirootfs, layers the pinned packages, adds the init, the
//! modules the init loads (appliance/modules and what they need) and the
//! static relay-native that `conformance build` stages, and writes
//! `target/appliance/<arch>/{vmlinuz,initramfs}`. An aarch64 kernel that is
//! an EFI zboot image is unpacked to a plain `Image`, so that direct boot
//! does not depend on the qemu version.
//!
//! `appliance update` rewrites the `[appliance]` pins to Alpine's latest
//! stable release and each package's version in that release's index,
//! checking each new sha256 by download. `appliance check-update` says
//! whether an update's whole diff is simple: a version increase within one
//! Alpine stable branch, in `pins.toml`'s `[appliance]` alone.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use toml::{Table, Value};

use crate::Result;
use crate::cmd::Cmd;

/// The architectures an appliance is built for, as Alpine names them.
pub const ARCHES: [&str; 2] = ["x86_64", "aarch64"];

/// Where Alpine's releases and packages are fetched from.
const MIRROR: &str = "https://dl-cdn.alpinelinux.org/alpine";

/// The appliance's pins for one architecture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arch {
    /// The architecture, as Alpine names it.
    pub name: String,
    /// The Alpine point release, `X.Y.Z`.
    pub alpine: String,
    pub netboot: Download,
    pub minirootfs: Download,
    pub packages: Vec<Package>,
}

/// One pinned download: where it is, and its sha256.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Download {
    pub url: String,
    pub sha256: String,
}

/// One pinned Alpine package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    pub version: String,
    pub download: Download,
}

/// The `[appliance]` pins, one entry per architecture of [`ARCHES`], read
/// from pins.toml's text. Every key is required.
pub fn pins(doc: &Table) -> Result<Vec<Arch>> {
    let appliance = doc
        .get("appliance")
        .and_then(Value::as_table)
        .ok_or("pins.toml has no table [appliance]")?;
    for key in appliance.keys() {
        if !ARCHES.contains(&key.as_str()) {
            return Err(format!(
                "pins.toml [appliance] has {key:?}, which is none of the architectures {ARCHES:?}"
            ));
        }
    }
    ARCHES
        .iter()
        .map(|arch| arch_pins(appliance, arch))
        .collect()
}

fn arch_pins(appliance: &Table, arch: &str) -> Result<Arch> {
    let at = format!("pins.toml [appliance.{arch}]");
    let t = appliance
        .get(arch)
        .and_then(Value::as_table)
        .ok_or_else(|| format!("{at} is missing"))?;
    let keys: BTreeSet<&str> = t.keys().map(String::as_str).collect();
    let want = BTreeSet::from(["alpine", "netboot", "minirootfs", "packages"]);
    if keys != want {
        return Err(format!(
            "{at} has the keys {keys:?}; it has exactly {want:?}"
        ));
    }
    let alpine = t
        .get("alpine")
        .and_then(Value::as_str)
        .filter(|v| point_release(v).is_some())
        .ok_or_else(|| format!("{at} alpine is not a point release X.Y.Z"))?
        .to_string();
    let netboot = download(t.get("netboot"), &format!("{at} netboot"))?;
    let minirootfs = download(t.get("minirootfs"), &format!("{at} minirootfs"))?;
    let mut packages = Vec::new();
    let list = t
        .get("packages")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{at} packages is not an array"))?;
    for (i, p) in list.iter().enumerate() {
        let where_ = format!("{at} packages[{i}]");
        let p = p
            .as_table()
            .ok_or_else(|| format!("{where_} is not a table"))?;
        let name = p
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{where_} has no name"))?;
        let version = p
            .get("version")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{where_} has no version"))?;
        let mut rest = p.clone();
        rest.remove("name");
        rest.remove("version");
        packages.push(Package {
            name: name.to_string(),
            version: version.to_string(),
            download: download(Some(&Value::Table(rest)), &where_)?,
        });
    }
    let pins = Arch {
        name: arch.to_string(),
        alpine,
        netboot,
        minirootfs,
        packages,
    };
    if let Some(problem) = form_problem(&pins) {
        return Err(format!("{at}: {problem}"));
    }
    Ok(pins)
}

fn download(value: Option<&Value>, at: &str) -> Result<Download> {
    let t = value
        .and_then(Value::as_table)
        .ok_or_else(|| format!("{at} is not a table"))?;
    let keys: BTreeSet<&str> = t.keys().map(String::as_str).collect();
    if keys != BTreeSet::from(["url", "sha256"]) {
        return Err(format!(
            "{at} has the keys {keys:?}; it has exactly url and sha256"
        ));
    }
    let url = t.get("url").and_then(Value::as_str).unwrap_or_default();
    let sha256 = t.get("sha256").and_then(Value::as_str).unwrap_or_default();
    if !url.starts_with(&format!("{MIRROR}/")) {
        return Err(format!("{at} url {url:?} is not under {MIRROR}/"));
    }
    if sha256.len() != 64 || !sha256.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')) {
        return Err(format!(
            "{at} sha256 {sha256:?} is not 64 lowercase hex digits"
        ));
    }
    Ok(Download {
        url: url.to_string(),
        sha256: sha256.to_string(),
    })
}

/// What is wrong with an architecture's pins' form, if anything: each URL
/// is the one Alpine's layout gives its name, version and architecture.
fn form_problem(p: &Arch) -> Option<String> {
    let want = urls(p);
    let got = std::iter::once(&p.netboot.url)
        .chain(std::iter::once(&p.minirootfs.url))
        .chain(p.packages.iter().map(|k| &k.download.url));
    for (got, want) in got.zip(want) {
        if *got != want {
            return Some(format!(
                "the url {got:?} is not {want:?}, which Alpine's layout gives it"
            ));
        }
    }
    let mut names = BTreeSet::new();
    for k in &p.packages {
        if !names.insert(&k.name) {
            return Some(format!("names the package {} twice", k.name));
        }
    }
    None
}

/// The URLs Alpine's layout gives an architecture's pins: the netboot and
/// minirootfs tarballs, then each package, in order.
fn urls(p: &Arch) -> Vec<String> {
    let branch = branch(&p.alpine);
    let release = format!("{MIRROR}/v{branch}/releases/{}", p.name);
    let mut out = vec![
        format!("{release}/alpine-netboot-{}-{}.tar.gz", p.alpine, p.name),
        format!("{release}/alpine-minirootfs-{}-{}.tar.gz", p.alpine, p.name),
    ];
    for k in &p.packages {
        out.push(format!(
            "{MIRROR}/v{branch}/main/{}/{}-{}.apk",
            p.name, k.name, k.version
        ));
    }
    out
}

/// `X.Y` of a point release `X.Y.Z`.
fn branch(release: &str) -> String {
    release
        .rsplit_once('.')
        .map_or(release, |(b, _)| b)
        .to_string()
}

/// The three numbers of a point release `X.Y.Z`.
fn point_release(v: &str) -> Option<(u32, u32, u32)> {
    let mut parts = v.split('.').map(|p| {
        (!p.is_empty()
            && p.chars().all(|c| c.is_ascii_digit())
            && (p == "0" || !p.starts_with('0')))
        .then(|| p.parse::<u32>().ok())
        .flatten()
    });
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Some(a)), Some(Some(b)), Some(Some(c)), None) => Some((a, b, c)),
        _ => None,
    }
}

/// Orders two Alpine package versions (`1.8.13-r0`) by their numbers in
/// turn: the dotted version, then the release; a suffix such as `_rc1`
/// orders by its numbers after the base's.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    fn numbers(v: &str) -> Vec<u64> {
        v.split(|c: char| !c.is_ascii_digit())
            .filter(|p| !p.is_empty())
            .map(|p| p.parse().unwrap_or(u64::MAX))
            .collect()
    }
    numbers(a).cmp(&numbers(b))
}

/// The `[appliance]` tables' text, as `update` writes them at the end of
/// pins.toml.
pub fn render(pins: &[Arch]) -> String {
    let mut out = String::from(APPLIANCE_HEADER);
    for p in pins {
        let _ = write!(
            out,
            "\n[appliance.{}]\nalpine = \"{}\"\nnetboot = {}\nminirootfs = {}\npackages = [\n",
            p.name,
            p.alpine,
            inline(&p.netboot),
            inline(&p.minirootfs)
        );
        for k in &p.packages {
            let _ = writeln!(
                out,
                "  {{ name = \"{}\", version = \"{}\", url = \"{}\", sha256 = \"{}\" }},",
                k.name, k.version, k.download.url, k.download.sha256
            );
        }
        out.push_str("]\n");
    }
    out
}

fn inline(d: &Download) -> String {
    format!("{{ url = \"{}\", sha256 = \"{}\" }}", d.url, d.sha256)
}

/// The comment that opens the `[appliance]` tables, the last of pins.toml.
const APPLIANCE_HEADER: &str =
    "# The appliance's inputs (appliance/, `cargo xtask appliance build`), per
# architecture: one Alpine point release of its latest stable branch, its
# netboot tarball (the kernel and its modules) and minirootfs (the base), and
# the packages the appliance layers on it, each by URL and sha256. Pinned
# only so that a release known to carry a critical CVE can be moved past
# surgically; `cargo xtask appliance update` rewrites these tables, which
# stay the last of this file.
[appliance]
";

/// pins.toml's text with its `[appliance]` tables, which are its last,
/// replaced by `pins`.
pub fn replace_appliance(text: &str, pins: &[Arch]) -> Result<String> {
    let start = text.find(APPLIANCE_HEADER).ok_or(
        "pins.toml does not end with the [appliance] tables as `appliance update` writes them",
    )?;
    Ok(format!("{}{}", &text[..start], render(pins)))
}

/// Builds the host architecture's appliance.
pub fn build(root: &Path) -> Result {
    if std::env::consts::OS != "linux" {
        return Err(format!(
            "the appliance is built on Linux, and this host is {}",
            std::env::consts::OS
        ));
    }
    let arch = host_arch()?;
    let doc = crate::pins::read_toml(&root.join("pins.toml"))?;
    let all = pins(&doc)?;
    let p = all
        .iter()
        .find(|p| p.name == arch)
        .ok_or_else(|| format!("pins.toml has no [appliance.{arch}]"))?;
    crate::relay::stage(root)?;
    let cache = root.join("target/appliance/cache");
    let work = root.join("target/appliance/work").join(arch);
    let out = root.join("target/appliance").join(arch);
    for dir in [&cache, &out] {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    if work.exists() {
        std::fs::remove_dir_all(&work)
            .map_err(|e| format!("cannot remove {}: {e}", work.display()))?;
    }
    let rootfs = work.join("rootfs");
    std::fs::create_dir_all(&rootfs)
        .map_err(|e| format!("cannot create {}: {e}", rootfs.display()))?;

    let netboot = fetch(&cache, &p.netboot)?;
    let minirootfs = fetch(&cache, &p.minirootfs)?;
    let packages: Vec<PathBuf> = p
        .packages
        .iter()
        .map(|k| fetch(&cache, &k.download))
        .collect::<Result<_>>()?;

    // The kernel and its modules, from the netboot tarball.
    Cmd::new("tar", &work)
        .args(["-xzf"])
        .args([netboot.as_os_str()])
        .args(["boot/vmlinuz-virt", "boot/modloop-virt"])
        .run()?;
    Cmd::new("unsquashfs", &work)
        .args(["-q", "-no-progress", "-d", "modloop", "boot/modloop-virt"])
        .run()
        .map_err(|e| format!("{e}: unsquashfs is squashfs-tools'"))?;
    // The base, then each package over it, as apk would lay them out.
    untar(&minirootfs, &rootfs)?;
    for apk in &packages {
        untar(apk, &rootfs)?;
        for meta in [".PKGINFO", ".pre-install", ".post-install", ".trigger"] {
            let _ = std::fs::remove_file(rootfs.join(meta));
        }
        remove_signatures(&rootfs)?;
    }
    install_modules(root, &work.join("modloop/modules"), &rootfs)?;
    copy(&root.join("appliance/init"), &rootfs.join("init"), 0o755)?;
    copy(
        &root.join("target/conformance/relay"),
        &rootfs.join("sbin/relay"),
        0o755,
    )?;

    let cpio = work.join("initramfs.cpio");
    write_cpio(&rootfs, &cpio)?;
    Cmd::new("gzip", &work)
        .args(["-9nf"])
        .args([cpio.as_os_str()])
        .run()?;
    std::fs::rename(work.join("initramfs.cpio.gz"), out.join("initramfs"))
        .map_err(|e| format!("cannot write {}: {e}", out.join("initramfs").display()))?;
    let kernel = std::fs::read(work.join("boot/vmlinuz-virt"))
        .map_err(|e| format!("cannot read the netboot kernel: {e}"))?;
    let kernel = plain_kernel(&work, kernel)?;
    std::fs::write(out.join("vmlinuz"), kernel)
        .map_err(|e| format!("cannot write {}: {e}", out.join("vmlinuz").display()))?;
    std::fs::remove_dir_all(&work).map_err(|e| format!("cannot remove {}: {e}", work.display()))?;
    println!(
        "appliance: built target/appliance/{arch}/vmlinuz and initramfs from Alpine {}",
        p.alpine
    );
    Ok(())
}

/// The host's architecture, as Alpine names it.
pub fn host_arch() -> Result<&'static str> {
    match std::env::consts::ARCH {
        "x86_64" => Ok("x86_64"),
        "aarch64" => Ok("aarch64"),
        other => Err(format!("no appliance for the host's architecture {other}")),
    }
}

/// The cached file of d, fetched if it is not there, and checked against
/// its sha256 either way.
fn fetch(cache: &Path, d: &Download) -> Result<PathBuf> {
    // Named by its sha256 too: the packages of two architectures share
    // their file names.
    let name = format!(
        "{}-{}",
        d.sha256.get(..16).unwrap_or_default(),
        d.url.rsplit('/').next().unwrap_or("download")
    );
    let path = cache.join(&name);
    if !path.exists() {
        let partial = cache.join(format!("{name}.part"));
        Cmd::new("curl", cache)
            .args(["-sSfL", "--retry", "3", "-o"])
            .args([partial.as_os_str()])
            .args([&d.url])
            .run()?;
        std::fs::rename(&partial, &path)
            .map_err(|e| format!("cannot move {}: {e}", partial.display()))?;
    }
    let got = sha256(&path)?;
    if got != d.sha256 {
        let _ = std::fs::remove_file(&path);
        return Err(format!(
            "{} has sha256 {got}, and pins.toml names {}: it was removed; the pin or the download is wrong",
            d.url, d.sha256
        ));
    }
    Ok(path)
}

/// A file's sha256, by `sha256sum`, or by macOS's `shasum`, which prints
/// the same line.
pub fn sha256(path: &Path) -> Result<String> {
    let tool: &[&str] = if cfg!(target_os = "macos") {
        &["shasum", "-a", "256"]
    } else {
        &["sha256sum"]
    };
    let out = Cmd::new(tool[0], Path::new("."))
        .args(&tool[1..])
        .args([path.as_os_str()])
        .read()?;
    Ok(out
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string())
}

fn untar(archive: &Path, into: &Path) -> Result {
    Cmd::new("tar", into)
        .args(["-xzf"])
        .args([archive.as_os_str()])
        .args(["--no-same-owner", "--warning=no-unknown-keyword"])
        .run()
}

/// Removes the signature files an apk leaves at the root (`.SIGN.*`).
fn remove_signatures(rootfs: &Path) -> Result {
    let entries =
        std::fs::read_dir(rootfs).map_err(|e| format!("cannot read {}: {e}", rootfs.display()))?;
    for e in entries.filter_map(std::result::Result::ok) {
        if e.file_name().to_string_lossy().starts_with(".SIGN.") {
            let _ = std::fs::remove_file(e.path());
        }
    }
    Ok(())
}

fn copy(from: &Path, to: &Path, mode: u32) -> Result {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    std::fs::copy(from, to)
        .map_err(|e| format!("cannot copy {} to {}: {e}", from.display(), to.display()))?;
    set_mode(to, mode)
}

/// Sets a file's Unix mode. The appliance is built on Linux; elsewhere
/// there is no mode to set, and `build` refuses first.
#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|e| format!("cannot set the mode of {}: {e}", path.display()))
}

#[cfg(not(unix))]
fn set_mode(path: &Path, _mode: u32) -> Result {
    Err(format!(
        "cannot set the mode of {}: the appliance is built on Linux",
        path.display()
    ))
}

/// A file's Unix mode, type bits included, as a cpio entry holds it.
#[cfg(unix)]
fn file_mode(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::MetadataExt as _;
    meta.mode()
}

#[cfg(not(unix))]
fn file_mode(meta: &std::fs::Metadata) -> u32 {
    if meta.is_dir() { 0o040_755 } else { 0o100_644 }
}

/// The sets of appliance/modules: `base`, which the appliance needs, and the
/// firewall's two backends, of which the init uses the first it loads.
pub const MODULE_SETS: [&str; 3] = ["base", "nf_tables", "legacy"];

/// Copies the modules of each set appliance/modules names that the kernel
/// has, and each module they need, from the modloop's tree to
/// `/lib/modules/<name>.ko`, and writes `/lib/modules/<set>.load-order`:
/// each module after the ones it needs. A firewall set the kernel lacks a
/// module of is left out, with a line; `base` lacking one, or the kernel
/// having neither firewall set, is an error.
fn install_modules(root: &Path, modloop: &Path, rootfs: &Path) -> Result {
    let list = std::fs::read_to_string(root.join("appliance/modules"))
        .map_err(|e| format!("cannot read appliance/modules: {e}"))?;
    let kdir = std::fs::read_dir(modloop)
        .map_err(|e| format!("cannot read {}: {e}", modloop.display()))?
        .filter_map(std::result::Result::ok)
        .map(|e| e.path())
        .find(|p| p.join("modules.dep").exists())
        .ok_or_else(|| format!("{} holds no kernel's modules.dep", modloop.display()))?;
    let dep = std::fs::read_to_string(kdir.join("modules.dep"))
        .map_err(|e| format!("cannot read modules.dep: {e}"))?;
    let builtin = std::fs::read_to_string(kdir.join("modules.builtin")).unwrap_or_default();
    let plan = module_plan(&module_sets(&list)?, &dep, &builtin)?;
    for (set, missing) in &plan.left_out {
        println!("appliance: the kernel has no {missing:?}, so the {set} firewall is left out");
    }
    let dest = rootfs.join("lib/modules");
    std::fs::create_dir_all(&dest).map_err(|e| format!("cannot create {}: {e}", dest.display()))?;
    let mut installed = BTreeSet::new();
    for (set, order) in &plan.kept {
        let mut lines = String::new();
        for path in order {
            let file = module_file(path);
            if installed.insert(file.clone()) {
                install_module(&kdir, path, &dest.join(&file))?;
            }
            lines.push_str(&file);
            lines.push('\n');
        }
        std::fs::write(dest.join(format!("{set}.load-order")), lines)
            .map_err(|e| format!("cannot write the {set} modules' load order: {e}"))?;
    }
    let firewalls: Vec<&str> = plan
        .kept
        .iter()
        .map(|(set, _)| set.as_str())
        .filter(|set| *set != "base")
        .collect();
    println!(
        "appliance: the firewall's backends: {}",
        firewalls.join(", ")
    );
    Ok(())
}

/// Writes the module at path, under the kernel's tree, to `to`, unpacked.
fn install_module(kdir: &Path, path: &str, to: &Path) -> Result {
    if Path::new(path).extension().is_some_and(|x| x == "ko") {
        return copy(&kdir.join(path), to, 0o644);
    }
    let tool = match path.rsplit('.').next() {
        Some("gz") => "gzip",
        Some("xz") => "xz",
        Some("zst") => "zstd",
        _ => {
            return Err(format!(
                "{path}: a module compressed in a way this build does not know"
            ));
        }
    };
    let out = Cmd::new(tool, kdir).args(["-dc", path]).output()?;
    if !out.status.success() {
        return Err(format!("{tool} -dc {path} failed"));
    }
    std::fs::write(to, out.stdout).map_err(|e| format!("cannot write {}: {e}", to.display()))
}

/// The sets of appliance/modules and their module names, in the order of
/// [`MODULE_SETS`]: one module to a line, its set and its name; blank lines
/// and those that start with `#` name none. Every set has a module.
pub fn module_sets(list: &str) -> Result<Vec<(String, Vec<String>)>> {
    let mut sets: Vec<(String, Vec<String>)> = MODULE_SETS
        .iter()
        .map(|s| ((*s).to_string(), Vec::new()))
        .collect();
    for (i, line) in list.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let [set, name] = words[..] else {
            return Err(format!(
                "appliance/modules line {}: {line:?} is not a set and a module name",
                i + 1
            ));
        };
        let Some((_, names)) = sets.iter_mut().find(|(s, _)| s == set) else {
            return Err(format!(
                "appliance/modules line {}: {set:?} is none of the sets {MODULE_SETS:?}",
                i + 1
            ));
        };
        names.push(name.to_string());
    }
    if let Some((set, _)) = sets.iter().find(|(_, names)| names.is_empty()) {
        return Err(format!(
            "appliance/modules names no module of the set {set}"
        ));
    }
    Ok(sets)
}

/// What the build installs of the module sets: each set the kernel has, with
/// its load order, and each firewall set it lacks, with the names missing.
#[derive(Debug, PartialEq, Eq)]
pub struct ModulePlan {
    pub kept: Vec<(String, Vec<String>)>,
    pub left_out: Vec<(String, Vec<String>)>,
}

/// The plan for sets over the kernel's modules.dep and modules.builtin:
/// `base` must be whole, and one firewall set at least.
pub fn module_plan(sets: &[(String, Vec<String>)], dep: &str, builtin: &str) -> Result<ModulePlan> {
    let mut plan = ModulePlan {
        kept: Vec::new(),
        left_out: Vec::new(),
    };
    for (set, names) in sets {
        match load_order(names, dep, builtin) {
            Ok(order) => plan.kept.push((set.clone(), order)),
            Err(missing) if set == "base" => {
                return Err(format!(
                    "appliance/modules names {missing:?} in the set base, which the kernel neither has as a module nor builds in"
                ));
            }
            Err(missing) => plan.left_out.push((set.clone(), missing)),
        }
    }
    if plan.kept.len() < 2 {
        return Err(format!(
            "the kernel has neither firewall backend: it lacks {:?}",
            plan.left_out
        ));
    }
    Ok(plan)
}

/// A module's name, as modprobe spells it, from its path: `_` for `-`.
fn module_name(path: &str) -> String {
    let file = path.rsplit('/').next().unwrap_or(path);
    let base = file.split(".ko").next().unwrap_or(file);
    base.replace('-', "_")
}

/// The file a module is installed as: its name and `.ko`.
fn module_file(path: &str) -> String {
    format!("{}.ko", module_name(path))
}

/// Each module's path in modules.dep, and the paths it needs, by name.
type Deps = std::collections::BTreeMap<String, (String, Vec<String>)>;

/// Puts path in order after each module it needs, once.
fn visit(path: &str, deps: &Deps, seen: &mut BTreeSet<String>, order: &mut Vec<String>) {
    let name = module_name(path);
    if !seen.insert(name.clone()) {
        return;
    }
    if let Some((_, needs)) = deps.get(&name) {
        for need in needs {
            visit(need, deps, seen, order);
        }
    }
    order.push(path.to_string());
}

/// The modules' paths in modules.dep, each after the ones it needs, for the
/// names wanted. A name built into the kernel (modules.builtin) needs no
/// file; the names that are neither are the error.
pub fn load_order(
    wanted: &[String],
    dep: &str,
    builtin: &str,
) -> std::result::Result<Vec<String>, Vec<String>> {
    let mut deps = std::collections::BTreeMap::new();
    for line in dep.lines() {
        if let Some((path, needs)) = line.split_once(':') {
            let needs: Vec<String> = needs.split_whitespace().map(str::to_string).collect();
            deps.insert(module_name(path), (path.to_string(), needs));
        }
    }
    let builtin: BTreeSet<String> = builtin.lines().map(module_name).collect();
    let mut order = Vec::new();
    let mut seen = BTreeSet::new();
    let mut missing = Vec::new();
    for want in wanted {
        let name = module_name(want);
        match deps.get(&name) {
            Some((path, _)) => visit(path, &deps, &mut seen, &mut order),
            None if builtin.contains(&name) => {}
            None => missing.push(want.clone()),
        }
    }
    if missing.is_empty() {
        Ok(order)
    } else {
        Err(missing)
    }
}

/// Writes the tree at `dir` as a newc cpio archive, its entries in sorted
/// order, owned by root, with no time: the same tree gives the same bytes.
fn write_cpio(dir: &Path, out: &Path) -> Result {
    let mut entries = Vec::new();
    walk(dir, dir, &mut entries)?;
    entries.sort();
    let mut buf = Vec::new();
    for (ino, rel) in entries.iter().enumerate() {
        let path = dir.join(rel);
        let meta = std::fs::symlink_metadata(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let data = if meta.file_type().is_symlink() {
            std::fs::read_link(&path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?
                .to_string_lossy()
                .into_owned()
                .into_bytes()
        } else if meta.is_file() {
            std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?
        } else {
            Vec::new()
        };
        cpio_entry(&mut buf, ino + 1, file_mode(&meta), 1, rel, &data);
    }
    cpio_entry(&mut buf, 0, 0, 1, "TRAILER!!!", &[]);
    std::fs::write(out, buf).map_err(|e| format!("cannot write {}: {e}", out.display()))
}

fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) -> Result {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    for e in entries.filter_map(std::result::Result::ok) {
        let path = e.path();
        let rel = path
            .strip_prefix(base)
            .map_err(|e| format!("{}: {e}", path.display()))?
            .to_string_lossy()
            .into_owned();
        out.push(rel);
        let ft = e
            .file_type()
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        if ft.is_dir() {
            walk(base, &path, out)?;
        }
    }
    Ok(())
}

/// One newc entry: its header, its name and its data, each padded to four
/// bytes.
fn cpio_entry(buf: &mut Vec<u8>, ino: usize, mode: u32, nlink: u32, name: &str, data: &[u8]) {
    let namesize = name.len() + 1;
    let _ = write!(
        Hex(buf),
        "070701{ino:08x}{mode:08x}{:08x}{:08x}{nlink:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{namesize:08x}{:08x}",
        0,
        0,
        0,
        data.len(),
        0,
        0,
        0,
        0,
        0
    );
    buf.extend_from_slice(name.as_bytes());
    buf.push(0);
    pad(buf);
    buf.extend_from_slice(data);
    pad(buf);
}

fn pad(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

/// A byte buffer as a `fmt::Write`.
struct Hex<'a>(&'a mut Vec<u8>);

impl std::fmt::Write for Hex<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

/// The kernel as qemu boots it directly: an EFI zboot image (aarch64's
/// `vmlinuz`) unpacked to its plain `Image`, any other as it is.
fn plain_kernel(work: &Path, kernel: Vec<u8>) -> Result<Vec<u8>> {
    let Some((payload, compression)) = zboot_payload(&kernel)? else {
        return Ok(kernel);
    };
    if compression != "gzip" {
        return Err(format!(
            "the kernel is an EFI zboot image compressed with {compression}, which this build does not unpack"
        ));
    }
    let packed = work.join("Image.gz");
    std::fs::write(&packed, payload)
        .map_err(|e| format!("cannot write {}: {e}", packed.display()))?;
    let out = Cmd::new("gzip", work).args(["-dc", "Image.gz"]).output()?;
    if !out.status.success() {
        return Err("gzip -dc of the zboot image's payload failed".into());
    }
    Ok(out.stdout)
}

/// The payload and its compression of an EFI zboot image (Linux's
/// drivers/firmware/efi/libstub/zboot-header.S): "MZ", then "zimg" at 4,
/// the payload's offset and size at 8 and 12, and the compression's name at
/// 24. `None` for a kernel that is not one.
pub fn zboot_payload(kernel: &[u8]) -> Result<Option<(&[u8], String)>> {
    if kernel.len() < 64 || &kernel[0..2] != b"MZ" || &kernel[4..8] != b"zimg" {
        return Ok(None);
    }
    let word = |at: usize| {
        let mut b = [0u8; 4];
        b.copy_from_slice(&kernel[at..at + 4]);
        u32::from_le_bytes(b) as usize
    };
    let (offset, size) = (word(8), word(12));
    let payload = kernel
        .get(offset..offset.saturating_add(size))
        .ok_or("the zboot image's payload lies outside it")?;
    let name: String = kernel[24..32]
        .iter()
        .take_while(|b| **b != 0)
        .map(|b| char::from(*b))
        .collect();
    Ok(Some((payload, name)))
}

/// `appliance update`: rewrites pins.toml's `[appliance]` tables to
/// Alpine's latest stable release and the newest version of each pinned
/// package in that branch's index, checking each new sha256 by download.
pub fn update(root: &Path) -> Result {
    let path = root.join("pins.toml");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read pins.toml: {e}"))?;
    let doc: Table = text
        .parse()
        .map_err(|e| format!("pins.toml does not parse: {e}"))?;
    let old = pins(&doc)?;
    let cache = root.join("target/appliance/cache");
    std::fs::create_dir_all(&cache)
        .map_err(|e| format!("cannot create {}: {e}", cache.display()))?;
    let mut new = Vec::new();
    for p in &old {
        let releases = Cmd::new("curl", root)
            .args(["-sSfL", "--retry", "3"])
            .args([format!(
                "{MIRROR}/latest-stable/releases/{}/latest-releases.yaml",
                p.name
            )])
            .read()?;
        let release = latest_release(&releases)?;
        let index = apk_index(root, &cache, &branch(&release.version), &p.name)?;
        let mut next = updated(p, &release, &index)?;
        // Each new tarball, checked against the sha256 the release file gives.
        for (new, old) in [
            (&next.netboot, &p.netboot),
            (&next.minirootfs, &p.minirootfs),
        ] {
            if new != old {
                fetch(&cache, new)?;
            }
        }
        for k in &mut next.packages {
            if !k.download.sha256.is_empty() {
                continue;
            }
            let file = cache.join(format!("{}-{}-{}.apk", p.name, k.name, k.version));
            Cmd::new("curl", root)
                .args(["-sSfL", "--retry", "3", "-o"])
                .args([file.as_os_str()])
                .args([&k.download.url])
                .run()?;
            k.download.sha256 = sha256(&file)?;
        }
        new.push(next);
    }
    if new == old {
        println!("appliance update: the pins are Alpine's latest stable already");
        return Ok(());
    }
    std::fs::write(&path, replace_appliance(&text, &new)?)
        .map_err(|e| format!("cannot write pins.toml: {e}"))?;
    for p in &new {
        println!("appliance update: {} is Alpine {}", p.name, p.alpine);
    }
    Ok(())
}

/// The APKINDEX text of a branch's main repository for arch.
fn apk_index(root: &Path, cache: &Path, branch: &str, arch: &str) -> Result<String> {
    let file = cache.join(format!("APKINDEX-{branch}-{arch}.tar.gz"));
    Cmd::new("curl", root)
        .args(["-sSfL", "--retry", "3", "-o"])
        .args([file.as_os_str()])
        .args([format!("{MIRROR}/v{branch}/main/{arch}/APKINDEX.tar.gz")])
        .run()?;
    Cmd::new("tar", cache)
        .args(["-xzOf"])
        .args([file.as_os_str()])
        .args(["APKINDEX"])
        .read()
}

/// A release as Alpine's latest-releases.yaml gives it: the version, and
/// the netboot and minirootfs tarballs' file names and sha256s.
#[derive(Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub netboot_sha256: String,
    pub minirootfs_sha256: String,
}

/// The release latest-releases.yaml describes: its entries of the flavors
/// alpine-netboot and alpine-minirootfs, which name one version.
pub fn latest_release(yaml: &str) -> Result<Release> {
    let mut entries: Vec<std::collections::BTreeMap<String, String>> = Vec::new();
    for line in yaml.lines() {
        if line.trim() == "-" {
            entries.push(std::collections::BTreeMap::new());
            continue;
        }
        if let (Some(entry), Some((k, v))) = (entries.last_mut(), line.trim().split_once(": "))
            && line.starts_with("  ")
            && !line.starts_with("   ")
        {
            entry.insert(k.to_string(), v.trim().to_string());
        }
    }
    let find = |flavor: &str| {
        entries
            .iter()
            .find(|e| e.get("flavor").map(String::as_str) == Some(flavor))
            .ok_or_else(|| format!("latest-releases.yaml has no {flavor} entry"))
    };
    let (netboot, mini) = (find("alpine-netboot")?, find("alpine-minirootfs")?);
    let version = netboot.get("version").cloned().unwrap_or_default();
    if point_release(&version).is_none() || mini.get("version") != Some(&version) {
        return Err(format!(
            "latest-releases.yaml names the netboot {version:?} and the minirootfs {:?}: one point release X.Y.Z is wanted",
            mini.get("version")
        ));
    }
    Ok(Release {
        version,
        netboot_sha256: netboot.get("sha256").cloned().unwrap_or_default(),
        minirootfs_sha256: mini.get("sha256").cloned().unwrap_or_default(),
    })
}

/// The newest version of each package an APKINDEX names.
fn index_versions(index: &str) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    let (mut name, mut version) = (None::<String>, None::<String>);
    for line in index.lines().chain(std::iter::once("")) {
        if line.is_empty() {
            if let (Some(n), Some(v)) = (name.take(), version.take()) {
                let newer = out
                    .get(&n)
                    .is_none_or(|old: &String| compare_versions(&v, old) == Ordering::Greater);
                if newer {
                    out.insert(n, v);
                }
            }
            continue;
        }
        if let Some(n) = line.strip_prefix("P:") {
            name = Some(n.to_string());
        } else if let Some(v) = line.strip_prefix("V:") {
            version = Some(v.to_string());
        }
    }
    out
}

/// An architecture's pins moved to release, with each package at its
/// version in index; a package's sha256 is the old one when its version did
/// not move, and empty, for `update` to fill by download, when it did. A
/// release older than the pinned one is an error.
pub fn updated(p: &Arch, release: &Release, index: &str) -> Result<Arch> {
    let (old, new) = (point_release(&p.alpine), point_release(&release.version));
    if new < old {
        return Err(format!(
            "Alpine's latest stable is {}, older than the pinned {}",
            release.version, p.alpine
        ));
    }
    let versions = index_versions(index);
    let mut next = Arch {
        name: p.name.clone(),
        alpine: release.version.clone(),
        netboot: Download {
            url: String::new(),
            sha256: release.netboot_sha256.clone(),
        },
        minirootfs: Download {
            url: String::new(),
            sha256: release.minirootfs_sha256.clone(),
        },
        packages: Vec::new(),
    };
    for k in &p.packages {
        let version = versions.get(&k.name).ok_or_else(|| {
            format!(
                "Alpine {}'s main index for {} has no package {}",
                release.version, p.name, k.name
            )
        })?;
        let sha256 = if *version == k.version && branch(&p.alpine) == branch(&release.version) {
            k.download.sha256.clone()
        } else {
            String::new()
        };
        next.packages.push(Package {
            name: k.name.clone(),
            version: version.clone(),
            download: Download {
                url: String::new(),
                sha256,
            },
        });
    }
    let urls = urls(&next);
    next.netboot.url.clone_from(&urls[0]);
    next.minirootfs.url.clone_from(&urls[1]);
    for (k, url) in next.packages.iter_mut().zip(&urls[2..]) {
        k.download.url.clone_from(url);
    }
    Ok(next)
}

/// `appliance check-update`: whether an update PR's whole diff is simple.
/// `base` and `head` are pins.toml at the trunk and at the PR's head, and
/// `changed` every file the PR changes. It is simple when pins.toml is the
/// only file changed, only its `[appliance]` tables differ, and in each
/// architecture Alpine moves to a higher point release of the same stable
/// branch, each package to a higher version, the same packages in the same
/// order, and every URL changes only in those versions. Otherwise it says
/// why not, each reason on its own line.
pub fn check_update(
    base: &str,
    head: &str,
    changed: &[String],
) -> std::result::Result<(), Vec<String>> {
    let mut why = Vec::new();
    for f in changed {
        if f != "pins.toml" {
            why.push(format!(
                "it changes {f}, and a simple update changes pins.toml alone"
            ));
        }
    }
    let parse = |text: &str, which: &str| -> std::result::Result<(Table, Vec<Arch>), String> {
        let doc: Table = text
            .parse()
            .map_err(|e| format!("pins.toml at the {which} does not parse: {e}"))?;
        let p = pins(&doc).map_err(|e| format!("at the {which}: {e}"))?;
        Ok((doc, p))
    };
    let (base_doc, base_pins) = match parse(base, "trunk") {
        Ok(v) => v,
        Err(e) => return Err(vec![e]),
    };
    let (head_doc, head_pins) = match parse(head, "head") {
        Ok(v) => v,
        Err(e) => {
            why.push(e);
            return Err(why);
        }
    };
    let rest = |doc: &Table| {
        let mut d = doc.clone();
        d.remove("appliance");
        d
    };
    if rest(&base_doc) != rest(&head_doc) {
        why.push("it changes pins.toml outside [appliance]".into());
    }
    for (b, h) in base_pins.iter().zip(&head_pins) {
        why.extend(
            arch_update(b, h)
                .into_iter()
                .map(|w| format!("{}: {w}", b.name)),
        );
    }
    if why.is_empty() { Ok(()) } else { Err(why) }
}

fn arch_update(b: &Arch, h: &Arch) -> Vec<String> {
    let mut why = Vec::new();
    match (point_release(&b.alpine), point_release(&h.alpine)) {
        (Some((b1, b2, b3)), Some((h1, h2, h3))) if (b1, b2) == (h1, h2) => {
            if h3 <= b3 {
                why.push(format!(
                    "Alpine {} to {} is not a higher point release",
                    b.alpine, h.alpine
                ));
            }
        }
        _ => why.push(format!(
            "Alpine {} to {} is a new stable branch, which is not a simple update",
            b.alpine, h.alpine
        )),
    }
    let names = |p: &Arch| {
        p.packages
            .iter()
            .map(|k| k.name.clone())
            .collect::<Vec<_>>()
    };
    if names(b) != names(h) {
        why.push(format!(
            "the packages change from {:?} to {:?}",
            names(b),
            names(h)
        ));
        return why;
    }
    for (bk, hk) in b.packages.iter().zip(&h.packages) {
        match compare_versions(&hk.version, &bk.version) {
            Ordering::Greater => {}
            Ordering::Equal if hk.version == bk.version => {
                if hk.download.sha256 != bk.download.sha256 {
                    why.push(format!(
                        "{} {} changes its sha256 with no version change",
                        hk.name, hk.version
                    ));
                }
            }
            _ => why.push(format!(
                "{} {} to {} is not a higher version",
                hk.name, bk.version, hk.version
            )),
        }
    }
    if b.alpine == h.alpine {
        for (what, bd, hd) in [
            ("the netboot tarball", &b.netboot, &h.netboot),
            ("the minirootfs", &b.minirootfs, &h.minirootfs),
        ] {
            if bd.sha256 != hd.sha256 {
                why.push(format!("{what} changes its sha256 with no version change"));
            }
        }
    }
    // pins() holds every URL to the one Alpine's layout gives its name and
    // version, so a URL that changes in more than its version (a host, a
    // path, a file) fails there, as the head's parse.
    why
}

/// `appliance check-update` over files: pins.toml at the trunk and at the
/// head, and the list of changed paths, one to a line. Prints each reason
/// an update is not simple, and fails with them.
pub fn check_update_files(base: &Path, head: &Path, changed: &Path) -> Result {
    let read = |p: &Path| {
        std::fs::read_to_string(p).map_err(|e| format!("cannot read {}: {e}", p.display()))
    };
    let changed: Vec<String> = read(changed)?
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    match check_update(&read(base)?, &read(head)?, &changed) {
        Ok(()) => {
            println!(
                "appliance check-update: simple: a point release of one stable branch, in pins.toml [appliance] alone"
            );
            Ok(())
        }
        Err(why) => {
            for w in &why {
                println!("appliance check-update: not simple: {w}");
            }
            Err(format!("the update is not simple: {}", why.join("; ")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn arch(arch: &str, alpine: &str, pkg_version: &str, sha: &str) -> Arch {
        let mut p = Arch {
            name: arch.into(),
            alpine: alpine.into(),
            netboot: Download {
                url: String::new(),
                sha256: sha.into(),
            },
            minirootfs: Download {
                url: String::new(),
                sha256: sha.into(),
            },
            packages: vec![Package {
                name: "iptables".into(),
                version: pkg_version.into(),
                download: Download {
                    url: String::new(),
                    sha256: sha.into(),
                },
            }],
        };
        let urls = urls(&p);
        p.netboot.url.clone_from(&urls[0]);
        p.minirootfs.url.clone_from(&urls[1]);
        p.packages[0].download.url.clone_from(&urls[2]);
        p
    }

    fn file(alpine: &str, pkg_version: &str, sha: &str) -> String {
        let text = format!(
            "[toolchains]\nhost = \"1.100.1\"\n\n{}",
            render(&[
                arch("x86_64", alpine, pkg_version, sha),
                arch("aarch64", alpine, pkg_version, sha),
            ])
        );
        text
    }

    fn check(base: &str, head: &str, changed: &[&str]) -> Vec<String> {
        let changed: Vec<String> = changed.iter().map(|s| (*s).to_string()).collect();
        check_update(base, head, &changed).err().unwrap_or_default()
    }

    #[test]
    fn rendered_pins_read_back() {
        let doc: Table = file("3.25.0", "1.8.13-r0", SHA_A).parse().unwrap();
        let p = pins(&doc).unwrap();
        assert_eq!(p[0], arch("x86_64", "3.25.0", "1.8.13-r0", SHA_A));
        assert_eq!(
            p[0].netboot.url,
            "https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/x86_64/alpine-netboot-3.25.0-x86_64.tar.gz"
        );
        assert_eq!(
            p[1].packages[0].download.url,
            "https://dl-cdn.alpinelinux.org/alpine/v3.25/main/aarch64/iptables-1.8.13-r0.apk"
        );
    }

    #[test]
    fn a_point_release_is_simple() {
        let base = file("3.25.0", "1.8.13-r0", SHA_A);
        let head = file("3.25.1", "1.8.13-r1", SHA_B);
        assert_eq!(check(&base, &head, &["pins.toml"]), Vec::<String>::new());
    }

    #[test]
    fn a_new_stable_branch_is_not_simple() {
        let base = file("3.25.0", "1.8.13-r0", SHA_A);
        let head = file("3.26.0", "1.8.14-r0", SHA_B);
        let why = check(&base, &head, &["pins.toml"]);
        assert!(
            why.iter()
                .any(|w| w.contains("x86_64: Alpine 3.25.0 to 3.26.0 is a new stable branch")),
            "{why:?}"
        );
    }

    #[test]
    fn a_lower_version_is_not_simple() {
        let base = file("3.25.1", "1.8.13-r1", SHA_A);
        let head = file("3.25.0", "1.8.13-r0", SHA_B);
        let why = check(&base, &head, &["pins.toml"]);
        assert!(
            why.iter()
                .any(|w| w.contains("3.25.1 to 3.25.0 is not a higher point release")),
            "{why:?}"
        );
        assert!(
            why.iter()
                .any(|w| w.contains("iptables 1.8.13-r1 to 1.8.13-r0 is not a higher version")),
            "{why:?}"
        );
    }

    #[test]
    fn a_changed_host_is_not_simple() {
        let base = file("3.25.0", "1.8.13-r0", SHA_A);
        let head = file("3.25.1", "1.8.13-r1", SHA_B).replace(
            "https://dl-cdn.alpinelinux.org/alpine/v3.25/main/x86_64/",
            "https://mirror.example/alpine/v3.25/main/x86_64/",
        );
        let why = check(&base, &head, &["pins.toml"]);
        assert!(
            why.iter()
                .any(|w| w.contains("is not under https://dl-cdn.alpinelinux.org/alpine/")),
            "{why:?}"
        );
    }

    #[test]
    fn a_changed_sha256_with_no_version_change_is_not_simple() {
        let base = file("3.25.0", "1.8.13-r0", SHA_A);
        let mut head_pins = [
            arch("x86_64", "3.25.1", "1.8.13-r0", SHA_A),
            arch("aarch64", "3.25.1", "1.8.13-r0", SHA_A),
        ];
        head_pins[0].packages[0].download.sha256 = SHA_B.into();
        let head = format!("[toolchains]\nhost = \"1.100.1\"\n\n{}", render(&head_pins));
        let why = check(&base, &head, &["pins.toml"]);
        assert_eq!(
            why,
            vec![
                "x86_64: iptables 1.8.13-r0 changes its sha256 with no version change".to_string()
            ]
        );
        let same = file("3.25.0", "1.8.13-r0", SHA_B);
        let why = check(&base, &same, &["pins.toml"]);
        assert!(
            why.iter().any(
                |w| w.contains("the netboot tarball changes its sha256 with no version change")
            ),
            "{why:?}"
        );
    }

    #[test]
    fn a_second_changed_file_is_not_simple() {
        let base = file("3.25.0", "1.8.13-r0", SHA_A);
        let head = file("3.25.1", "1.8.13-r1", SHA_B);
        assert_eq!(
            check(&base, &head, &["pins.toml", "appliance/init"]),
            vec![
                "it changes appliance/init, and a simple update changes pins.toml alone"
                    .to_string()
            ]
        );
    }

    #[test]
    fn a_change_outside_the_appliance_tables_is_not_simple() {
        let base = file("3.25.0", "1.8.13-r0", SHA_A);
        let head = file("3.25.1", "1.8.13-r1", SHA_B).replace("1.100.1", "1.100.2");
        assert_eq!(
            check(&base, &head, &["pins.toml"]),
            vec!["it changes pins.toml outside [appliance]".to_string()]
        );
    }

    const RELEASES: &str = "---
-
  title: \"Netboot\"
  branch: v3.25
  arch: x86_64
  version: 3.25.1
  flavor: alpine-netboot
  file: alpine-netboot-3.25.1-x86_64.tar.gz
  sha256: cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc
-
  title: \"Mini root filesystem\"
  branch: v3.25
  arch: x86_64
  version: 3.25.1
  flavor: alpine-minirootfs
  file: alpine-minirootfs-3.25.1-x86_64.tar.gz
  sha256: dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd
";

    const INDEX: &str = "C:Q1abc=
P:iptables
V:1.8.13-r0
A:x86_64

C:Q1def=
P:iptables
V:1.8.13-r2
A:x86_64

C:Q1ghi=
P:libmnl
V:1.0.5-r2
";

    #[test]
    fn update_moves_to_the_latest_release_and_each_packages_newest_version() {
        let release = latest_release(RELEASES).unwrap();
        assert_eq!(release.version, "3.25.1");
        let old = arch("x86_64", "3.25.0", "1.8.13-r0", SHA_A);
        let new = updated(&old, &release, INDEX).unwrap();
        assert_eq!(new.alpine, "3.25.1");
        assert_eq!(new.netboot.sha256, "c".repeat(64));
        assert_eq!(new.minirootfs.sha256, "d".repeat(64));
        assert_eq!(
            new.netboot.url,
            "https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/x86_64/alpine-netboot-3.25.1-x86_64.tar.gz"
        );
        assert_eq!(new.packages[0].version, "1.8.13-r2");
        assert_eq!(
            new.packages[0].download.url,
            "https://dl-cdn.alpinelinux.org/alpine/v3.25/main/x86_64/iptables-1.8.13-r2.apk"
        );
        // A moved package's sha256 is left for update to fill by download.
        assert_eq!(new.packages[0].download.sha256, "");
    }

    #[test]
    fn update_keeps_an_unmoved_packages_sha256_and_refuses_an_older_release() {
        let release = latest_release(RELEASES).unwrap();
        let old = arch("x86_64", "3.25.0", "1.8.13-r2", SHA_A);
        assert_eq!(
            updated(&old, &release, INDEX).unwrap().packages[0]
                .download
                .sha256,
            SHA_A
        );
        let newer = arch("x86_64", "3.25.2", "1.8.13-r2", SHA_A);
        assert_eq!(
            updated(&newer, &release, INDEX).unwrap_err(),
            "Alpine's latest stable is 3.25.1, older than the pinned 3.25.2"
        );
        let missing = Arch {
            packages: vec![Package {
                name: "nftables".into(),
                ..old.packages[0].clone()
            }],
            ..old
        };
        assert!(
            updated(&missing, &release, INDEX)
                .unwrap_err()
                .contains("has no package nftables")
        );
    }

    #[test]
    fn update_rewrites_only_the_appliance_tables() {
        let text = file("3.25.0", "1.8.13-r0", SHA_A);
        let new = [
            arch("x86_64", "3.25.1", "1.8.13-r2", SHA_B),
            arch("aarch64", "3.25.1", "1.8.13-r2", SHA_B),
        ];
        let out = replace_appliance(&text, &new).unwrap();
        assert!(out.starts_with("[toolchains]\nhost = \"1.100.1\"\n\n# The appliance's inputs"));
        let doc: Table = out.parse().unwrap();
        assert_eq!(pins(&doc).unwrap(), new);
        assert!(replace_appliance("[toolchains]\n", &new).is_err());
    }

    #[test]
    fn versions_order_by_their_numbers() {
        assert_eq!(
            compare_versions("1.8.13-r1", "1.8.13-r0"),
            Ordering::Greater
        );
        assert_eq!(compare_versions("1.8.9-r0", "1.8.13-r0"), Ordering::Less);
        assert_eq!(compare_versions("1.10.0-r0", "1.9.9-r9"), Ordering::Greater);
    }

    #[test]
    fn the_load_order_puts_each_module_after_those_it_needs() {
        let dep = "kernel/net/netfilter/nf_tables.ko: kernel/net/netfilter/nfnetlink.ko kernel/lib/libcrc32c.ko
kernel/net/netfilter/nfnetlink.ko:
kernel/lib/libcrc32c.ko:
kernel/net/netfilter/nft-compat.ko: kernel/net/netfilter/nf_tables.ko kernel/net/netfilter/nfnetlink.ko
kernel/drivers/net/virtio_net.ko:
";
        let want = vec![
            "nft_compat".to_string(),
            "virtio_net".to_string(),
            "af_packet".to_string(),
        ];
        let order = load_order(&want, dep, "kernel/net/packet/af_packet.ko\n").unwrap();
        assert_eq!(
            order,
            vec![
                "kernel/net/netfilter/nfnetlink.ko",
                "kernel/lib/libcrc32c.ko",
                "kernel/net/netfilter/nf_tables.ko",
                "kernel/net/netfilter/nft-compat.ko",
                "kernel/drivers/net/virtio_net.ko",
            ]
        );
        assert_eq!(
            module_file("kernel/net/netfilter/nft-compat.ko.gz"),
            "nft_compat.ko"
        );
        assert_eq!(
            load_order(&["ip_tables".to_string()], dep, ""),
            Err(vec!["ip_tables".to_string()])
        );
    }

    const SETS: &str = "# a comment
base virtio_net

nf_tables nft_compat
legacy ip_tables
legacy xt_state
";

    #[test]
    fn the_module_sets_are_read_by_set_and_name() {
        assert_eq!(
            module_sets(SETS).unwrap(),
            vec![
                ("base".to_string(), vec!["virtio_net".to_string()]),
                ("nf_tables".to_string(), vec!["nft_compat".to_string()]),
                (
                    "legacy".to_string(),
                    vec!["ip_tables".to_string(), "xt_state".to_string()]
                ),
            ]
        );
        let err = module_sets("virtio_net\n").unwrap_err();
        assert!(
            err.contains("line 1") && err.contains("not a set and a module name"),
            "{err}"
        );
        let err = module_sets("firewall nft_compat\n").unwrap_err();
        assert!(err.contains("is none of the sets"), "{err}");
        let err = module_sets("base virtio_net\nnf_tables nft_compat\n").unwrap_err();
        assert_eq!(err, "appliance/modules names no module of the set legacy");
    }

    const DEP: &str = "kernel/net/netfilter/nf_tables.ko: kernel/net/netfilter/nfnetlink.ko
kernel/net/netfilter/nfnetlink.ko:
kernel/net/netfilter/nft-compat.ko: kernel/net/netfilter/nf_tables.ko kernel/net/netfilter/nfnetlink.ko
kernel/net/netfilter/xt_state.ko:
kernel/drivers/net/virtio_net.ko:
";

    #[test]
    fn a_firewall_set_the_kernel_lacks_is_left_out() {
        let plan = module_plan(&module_sets(SETS).unwrap(), DEP, "").unwrap();
        assert_eq!(
            plan.kept,
            vec![
                (
                    "base".to_string(),
                    vec!["kernel/drivers/net/virtio_net.ko".to_string()]
                ),
                (
                    "nf_tables".to_string(),
                    vec![
                        "kernel/net/netfilter/nfnetlink.ko".to_string(),
                        "kernel/net/netfilter/nf_tables.ko".to_string(),
                        "kernel/net/netfilter/nft-compat.ko".to_string(),
                    ]
                ),
            ]
        );
        assert_eq!(
            plan.left_out,
            vec![("legacy".to_string(), vec!["ip_tables".to_string()])]
        );
        // A set the kernel builds in whole is kept, with nothing to load.
        let plan = module_plan(
            &module_sets(SETS).unwrap(),
            DEP,
            "kernel/net/ipv4/netfilter/ip_tables.ko\n",
        )
        .unwrap();
        assert_eq!(
            plan.kept[2],
            (
                "legacy".to_string(),
                vec!["kernel/net/netfilter/xt_state.ko".to_string()]
            )
        );
        assert_eq!(plan.left_out, Vec::<(String, Vec<String>)>::new());
    }

    #[test]
    fn a_kernel_without_base_or_either_firewall_fails() {
        let no_nft = DEP.replace("nft-compat", "nft-other");
        let err = module_plan(&module_sets(SETS).unwrap(), &no_nft, "").unwrap_err();
        assert!(
            err.starts_with("the kernel has neither firewall backend"),
            "{err}"
        );
        assert!(
            err.contains("nft_compat") && err.contains("ip_tables"),
            "{err}"
        );
        let no_virtio = DEP.replace("virtio_net", "virtio_other");
        let err = module_plan(&module_sets(SETS).unwrap(), &no_virtio, "").unwrap_err();
        assert!(err.contains("[\"virtio_net\"] in the set base"), "{err}");
    }

    #[test]
    fn a_cpio_entry_is_a_padded_newc_header_name_and_data() {
        let mut buf = Vec::new();
        cpio_entry(&mut buf, 1, 0o100_755, 1, "init", b"#!/bin/sh\n");
        assert_eq!(&buf[..6], b"070701");
        assert_eq!(buf.len() % 4, 0);
        assert_eq!(&buf[110..115], b"init\0");
        assert_eq!(buf.len(), 116 + 12);
    }

    #[test]
    fn a_zboot_image_gives_its_payload_and_others_none() {
        let mut k = vec![0u8; 80];
        k[0..2].copy_from_slice(b"MZ");
        k[4..8].copy_from_slice(b"zimg");
        k[8..12].copy_from_slice(&64u32.to_le_bytes());
        k[12..16].copy_from_slice(&4u32.to_le_bytes());
        k[24..28].copy_from_slice(b"gzip");
        k[64..68].copy_from_slice(b"\x1f\x8b\x08\x00");
        let (payload, name) = zboot_payload(&k).unwrap().unwrap();
        assert_eq!(payload, b"\x1f\x8b\x08\x00");
        assert_eq!(name, "gzip");
        assert!(zboot_payload(b"not a kernel").unwrap().is_none());
    }
}
