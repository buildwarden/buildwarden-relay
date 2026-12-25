//! `cargo xtask appliance`: the relay's Linux appliance for qemu, one per
//! architecture, a kernel and one initramfs that qemu boots directly
//! (appliance/, docs/running.md "The appliance").
//!
//! `appliance build` (Linux and macOS, with network) fetches the Alpine
//! netboot tarball pins.toml's `[appliance.<arch>]` names into
//! `target/appliance/cache`, checks it against its sha256 before use, and
//! writes `target/appliance/<arch>/`:
//!
//! - `vmlinuz`, Alpine's linux-virt kernel, unchanged. An EFI zboot image
//!   (aarch64's) is unpacked to the plain `Image` in it, so that direct boot
//!   does not depend on the qemu version;
//! - `initramfs`, all the rest: the init (appliance/init), the static
//!   relay-native, the modules appliance/modules names with those they need,
//!   and their load order;
//! - `manifest.json`, every file of both with its size, sha256 and origin,
//!   and where the kernel's source is, with the offer of it ([`source`]).
//!
//! It uses nothing of tar, gzip and unsquashfs that GNU's or Linux's has
//! and macOS's has not, and takes out of the module image only the files it
//! needs: the image holds names that differ in case alone, which macOS's
//! file system cannot.
//!
//! `appliance check` holds the files to their manifest and boots them
//! ([`check`]), wherever they were built, `appliance check-vz` the same on a
//! Mac under Apple's Virtualization framework ([`check_vz`]), and `appliance
//! check-firewall` holds the init's rules to appliance/firewall.nft
//! ([`firewall`]).
//!
//! `appliance update` rewrites the `[appliance]` pins to Alpine's latest
//! stable release, checking each new checksum by download. `appliance
//! check-update` says whether an update's whole diff is simple: a version
//! increase within one Alpine stable branch, in `pins.toml`'s `[appliance]`
//! alone.

pub mod check;
pub mod check_vz;
pub mod disk;
pub mod firewall;
pub mod hyperv;
pub mod source;

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use toml::{Table, Value};

use crate::Result;
use crate::cmd::Cmd;

/// The architectures an appliance is built for, as Alpine names them.
pub const ARCHES: [&str; 2] = ["x86_64", "aarch64"];

/// Where Alpine's releases are fetched from.
pub(crate) const MIRROR: &str = "https://dl-cdn.alpinelinux.org/alpine";

/// The appliance's pins for one architecture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arch {
    /// The architecture, as Alpine names it.
    pub name: String,
    /// The Alpine point release, `X.Y.Z`.
    pub alpine: String,
    /// Its netboot tarball: the kernel and its modules.
    pub netboot: Download,
    /// `x86_64`'s alone: the `systemd-efistub` package of the release's branch,
    /// whose stub the Hyper-V variant's UKI is built on ([`hyperv`]).
    pub efistub: Option<Download>,
    /// The upstream files that package is built from
    /// ([`source::stub_version_urls`]), as `source` is the kernel's; empty
    /// where there is no stub.
    pub efistub_source: Vec<Download>,
    /// The version of its kernel, `X.Y.Z`.
    pub linux: String,
    /// The upstream files that kernel is built from, in the order of
    /// [`source::urls`]: nothing here fetches them, and the offer names them.
    pub source: Vec<Download>,
}

/// One pinned download: where it is, and its sha256.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Download {
    pub url: String,
    pub sha256: String,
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
    // The Hyper-V variant is x86_64's alone, and so is its stub.
    let mut want = BTreeSet::from(["alpine", "netboot", "linux", "source"]);
    if arch == hyperv::ARCH {
        want.extend(["efistub", "efistub_source"]);
        if !keys.contains("efistub_source") {
            return Err(format!("{at} has no efistub_source"));
        }
    }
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
    let netboot = download(t.get("netboot"), &format!("{at} netboot"), MIRROR)?;
    // The one URL Alpine's layout gives the release and the architecture.
    let want = netboot_url(&alpine, arch);
    if netboot.url != want {
        return Err(format!(
            "{at}: the url {:?} is not {want:?}, which Alpine's layout gives it",
            netboot.url
        ));
    }
    let (efistub, efistub_source) = match t.get("efistub") {
        Some(value) => {
            let d = download(Some(value), &format!("{at} efistub"), MIRROR)?;
            let version = hyperv::efistub_version(&d.url, &alpine)
                .map_err(|e| format!("{at} efistub: {e}"))?;
            let want = source::stub_version_urls(&version).ok_or_else(|| {
                format!("{at} efistub {version} is not of a systemd release whose source is known")
            })?;
            let of = format!("systemd-efistub {version}");
            let files = sources(t, "efistub_source", &at, source::SYSTEMD, &want, &of)?;
            (Some(d), files)
        }
        None => (None, Vec::new()),
    };
    let linux = t
        .get("linux")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let want =
        source::urls(&linux).ok_or_else(|| format!("{at} linux is not a kernel version X.Y.Z"))?;
    let source = sources(
        t,
        "source",
        &at,
        source::KERNEL_ORG,
        &want,
        &format!("Linux {linux}"),
    )?;
    Ok(Arch {
        name: arch.to_string(),
        alpine,
        netboot,
        efistub,
        efistub_source,
        linux,
        source,
    })
}

/// The list of pinned downloads at `key` of the table `t`, each under
/// `under`, which must be `want`, the upstream files of `of`.
fn sources(
    t: &Table,
    key: &str,
    at: &str,
    under: &str,
    want: &[String],
    of: &str,
) -> Result<Vec<Download>> {
    let files = t
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{at} {key} is not a list of files"))?
        .iter()
        .map(|file| download(Some(file), &format!("{at} {key}"), under))
        .collect::<Result<Vec<_>>>()?;
    let urls: Vec<&str> = files.iter().map(|f| &f.url[..]).collect();
    if urls != want {
        return Err(format!(
            "{at}: the {key}'s urls {urls:?} are not {want:?}, the files of {of}"
        ));
    }
    Ok(files)
}

/// The pinned download at `at`, a table of exactly `url`, under `under`, and
/// `sha256`.
pub fn download(value: Option<&Value>, at: &str, under: &str) -> Result<Download> {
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
    if !url.starts_with(&format!("{under}/")) {
        return Err(format!("{at} url {url:?} is not under {under}/"));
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

/// Where Alpine has the netboot tarball of a release for an architecture.
fn netboot_url(release: &str, arch: &str) -> String {
    format!(
        "{MIRROR}/v{}/releases/{arch}/alpine-netboot-{release}-{arch}.tar.gz",
        branch(release)
    )
}

/// `X.Y` of a point release `X.Y.Z`.
pub fn branch(release: &str) -> String {
    release
        .rsplit_once('.')
        .map_or(release, |(b, _)| b)
        .to_string()
}

/// The three numbers of a point release `X.Y.Z`.
pub fn point_release(v: &str) -> Option<(u32, u32, u32)> {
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

/// The `[appliance]` tables' text, as `update` writes them at the end of
/// pins.toml.
pub fn render(pins: &[Arch]) -> String {
    let list = |out: &mut String, key: &str, files: &[Download]| {
        let _ = writeln!(out, "{key} = [");
        for f in files {
            let _ = writeln!(
                out,
                "  {{ url = \"{}\", sha256 = \"{}\" }},",
                f.url, f.sha256
            );
        }
        out.push_str("]\n");
    };
    let mut out = String::from(APPLIANCE_HEADER);
    for p in pins {
        let _ = write!(
            out,
            "\n[appliance.{}]\nalpine = \"{}\"\nnetboot = {{ url = \"{}\", sha256 = \"{}\" }}\n",
            p.name, p.alpine, p.netboot.url, p.netboot.sha256
        );
        if let Some(stub) = &p.efistub {
            let _ = writeln!(
                out,
                "efistub = {{ url = \"{}\", sha256 = \"{}\" }}",
                stub.url, stub.sha256
            );
            list(&mut out, "efistub_source", &p.efistub_source);
        }
        let _ = writeln!(out, "linux = \"{}\"", p.linux);
        list(&mut out, "source", &p.source);
    }
    out
}

/// The comment that opens the `[appliance]` tables, the last of pins.toml.
const APPLIANCE_HEADER: &str =
    "# The appliance's inputs (appliance/, `cargo xtask appliance build`), per
# architecture: one Alpine point release of its latest stable branch and its
# netboot tarball, by URL and sha256, which the kernel and its modules are
# taken from; on x86_64 also the branch's systemd-efistub package, whose stub
# the Hyper-V variant's UKI is built on. Pinned only so that a release known
# to carry a critical CVE can be moved past surgically. Besides, the version
# of that kernel, and the upstream files Alpine builds it (source) and the stub
# (efistub_source) from, by URL and sha256: the build fetches none of them,
# and holds the version to the kernel's; they are what the image and a
# release's notes give as the source of each, and offer (Alpine's recipes give
# their sha512). `cargo xtask appliance update` rewrites these tables, which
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

/// One file of the initramfs.
struct File {
    path: String,
    mode: u32,
    data: Vec<u8>,
    /// Where it comes from, as the manifest says.
    origin: String,
}

/// The initramfs's directories, each empty but for the files under it: the
/// init mounts the kernel's file systems on `dev`, `proc` and `sys`.
const DIRECTORIES: [&str; 6] = ["dev", "lib", "lib/modules", "proc", "sbin", "sys"];

/// The kernel's file and its modules' image in the netboot tarball.
const KERNEL: &str = "boot/vmlinuz-virt";
const MODLOOP: &str = "boot/modloop-virt";

/// The files an appliance is.
pub const FILES: [&str; 3] = ["vmlinuz", "initramfs", "manifest.json"];

/// Where the appliance of `arch` is written.
pub fn dir(root: &Path, arch: &str) -> PathBuf {
    root.join("target/appliance").join(arch)
}

/// Builds the appliance of `arch`, by default the host's.
pub fn build(root: &Path, arch: Option<&str>) -> Result {
    require_host(root)?;
    let arch = match arch {
        Some(arch) => arch,
        None => host_arch()?,
    };
    let image = assemble(root, arch, &["appliance/modules"], arch)?;
    let manifest = manifest(&image.built(), |data| digest(&image.work, data))?;
    let out = dir(root, arch);
    for (name, data) in
        FILES
            .into_iter()
            .zip([&image.kernel[..], &image.initramfs, manifest.as_bytes()])
    {
        write(&out.join(name), data)?;
    }
    println!(
        "appliance: built target/appliance/{arch}/{{{}}}: Alpine {}'s linux-virt {}, {} bytes, and an initramfs of {} files, {} bytes",
        FILES.join(","),
        image.pins.alpine,
        image.linux,
        image.kernel.len(),
        image.files.len(),
        image.initramfs.len()
    );
    image.done()
}

pub(crate) fn write(to: &Path, data: &[u8]) -> Result {
    std::fs::write(to, data).map_err(|e| format!("cannot write {}: {e}", to.display()))
}

/// An appliance's parts, made in its work directory and not yet written
/// out: the kernel, and an initramfs of the modules some lists name.
pub(crate) struct Image {
    pub pins: Arch,
    /// The kernel's version, as its modules' directory names it.
    pub linux: String,
    /// The kernel as Alpine ships it.
    pub shipped: Vec<u8>,
    /// Whether `kernel` was unpacked from it.
    pub unpacked: bool,
    pub kernel: Vec<u8>,
    files: Vec<File>,
    pub initramfs: Vec<u8>,
    /// The source of the kernel and the offer of it ([`source::offer`]).
    offer: String,
    /// Where it was made, `target/appliance/work/<name>`, removed by
    /// [`Image::done`].
    pub work: PathBuf,
}

impl Image {
    fn built(&self) -> Built<'_> {
        Built {
            pins: &self.pins,
            linux: &self.linux,
            shipped: &self.shipped,
            unpacked: self.unpacked,
            kernel: &self.kernel,
            initramfs: &self.initramfs,
            files: &self.files,
            offer: &self.offer,
        }
    }

    /// Its manifest, as [`manifest`] writes it.
    pub fn manifest(&self) -> Result<String> {
        manifest(&self.built(), |data| digest(&self.work, data))
    }

    /// The sha256 of `data`.
    pub fn digest(&self, data: &[u8]) -> Result<String> {
        digest(&self.work, data)
    }

    pub fn files(&self) -> usize {
        self.files.len()
    }

    /// Removes the work directory.
    pub fn done(self) -> Result {
        std::fs::remove_dir_all(&self.work)
            .map_err(|e| format!("cannot remove {}: {e}", self.work.display()))
    }
}

/// The parts of `arch`'s appliance whose initramfs holds the modules
/// `lists` name, in their order, with those they need, made in
/// `target/appliance/work/<name>` and the output directory of `name` made.
/// The host is one [`require_host`] takes.
pub(crate) fn assemble(root: &Path, arch: &str, lists: &[&str], name: &str) -> Result<Image> {
    let doc = crate::pins::read_toml(&root.join("pins.toml"))?;
    let p = pins(&doc)?
        .into_iter()
        .find(|p| p.name == arch)
        .ok_or_else(|| format!("pins.toml has no [appliance.{arch}]"))?;
    let version = crate::release::version()?;
    let mut wanted = Vec::new();
    for list in lists {
        let text = std::fs::read_to_string(root.join(list))
            .map_err(|e| format!("cannot read {list}: {e}"))?;
        wanted.extend(module_names(&text));
    }

    let init = crate::relay::static_binary(root, arch, "relay-init", "init")?;
    let relay = crate::relay::static_binary(root, arch, "relay-native", "release")?;
    let cache = root.join("target/appliance/cache");
    let work = root.join("target/appliance/work").join(name);
    let out = dir(root, name);
    if work.exists() {
        std::fs::remove_dir_all(&work)
            .map_err(|e| format!("cannot remove {}: {e}", work.display()))?;
    }
    for dir in [&cache, &work, &out] {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }

    let netboot = fetch(&cache, &p.netboot)?;
    Cmd::new("tar", &work)
        .args(["-xzf"])
        .args([netboot.as_os_str()])
        .args([KERNEL, MODLOOP])
        .run()?;
    let (linux, modules) = modules(&work, &wanted, &lists.join(" and "))?;

    let ours = |path: &str| format!("buildwarden-relay {version}, {path}");
    let mut files = vec![
        File {
            path: "init".into(),
            mode: 0o100_755,
            data: init,
            origin: ours("appliance/init"),
        },
        File {
            path: "sbin/relay".into(),
            mode: 0o100_755,
            data: relay,
            origin: ours("crates/relay-native"),
        },
        File {
            path: "lib/modules/load-order".into(),
            mode: 0o100_644,
            data: modules
                .iter()
                .flat_map(|(file, _)| [file, "\n"])
                .collect::<String>()
                .into_bytes(),
            origin: "written by the build".into(),
        },
    ];
    files.extend(modules.into_iter().map(|(file, data)| File {
        path: format!("lib/modules/{file}"),
        mode: 0o100_644,
        data,
        origin: format!("linux-virt {linux}, {MODLOOP}"),
    }));
    files.sort_by(|a, b| a.path.cmp(&b.path));

    let shipped = std::fs::read(work.join(KERNEL))
        .map_err(|e| format!("cannot read the netboot kernel: {e}"))?;
    let unpacked = unpack_kernel(&work, &shipped)?;
    let initramfs = gzip(&work, &cpio(&files))?;
    let offer = source::offer(root, &p, &linux)?;
    Ok(Image {
        pins: p,
        linux,
        unpacked: unpacked.is_some(),
        kernel: unpacked.unwrap_or_else(|| shipped.clone()),
        shipped,
        files,
        initramfs,
        offer,
        work,
    })
}

/// Refuses a host that is neither Linux nor macOS, and, naming the command
/// that installs it, one with no `unsquashfs`, which neither has of its own.
fn require_host(root: &Path) -> Result {
    let os = std::env::consts::OS;
    if !matches!(os, "linux" | "macos") {
        return Err(format!(
            "the appliance is built on Linux and macOS, and this host is {os}"
        ));
    }
    let install = if cfg!(target_os = "macos") {
        "brew install squashfs"
    } else {
        "sudo apt-get install squashfs-tools"
    };
    Cmd::new("unsquashfs", root)
        .args(["-version"])
        .output()
        .map(drop)
        .map_err(|e| format!("{e}: the appliance's kernel modules are in a squashfs image; install unsquashfs with `{install}`"))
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
pub fn fetch(cache: &Path, d: &Download) -> Result<PathBuf> {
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

/// A file's sha256.
pub fn sha256(path: &Path) -> Result<String> {
    digest_file(path, "256")
}

/// A file's SHA-2 digest of `bits`, by `sha256sum` or `sha512sum`, or by
/// macOS's `shasum`, which prints the same line.
fn digest_file(path: &Path, bits: &str) -> Result<String> {
    let cmd = if cfg!(target_os = "macos") {
        Cmd::new("shasum", Path::new(".")).args(["-a", bits])
    } else {
        Cmd::new(&format!("sha{bits}sum"), Path::new("."))
    };
    let out = cmd.args([path.as_os_str()]).read()?;
    Ok(out
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string())
}

/// The sha256 of `data`, which it writes to a file of `work` for the tool.
fn digest(work: &Path, data: &[u8]) -> Result<String> {
    let file = work.join("digest");
    std::fs::write(&file, data).map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    sha256(&file)
}

/// The module names of appliance/modules: one to a line, blank lines and
/// comments aside.
fn module_names(list: &str) -> Vec<String> {
    list.lines()
        .map(|line| line.split('#').next().unwrap_or_default().trim())
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

/// A module: its file's name in the image, and its bytes.
type Module = (String, Vec<u8>);

/// The kernel's version, and each module of `wanted` and all they need, out
/// of the module image under `work`, in load order.
fn modules(work: &Path, wanted: &[String], lists: &str) -> Result<(String, Vec<Module>)> {
    let extract = |what: &[String]| {
        // -f: the second run writes into the first one's directory.
        Cmd::new("unsquashfs", work)
            .args(["-q", "-no-progress", "-f", "-d", "modloop", MODLOOP])
            .args(what)
            .run()
    };
    extract(&[
        "modules/*/modules.dep".into(),
        "modules/*/modules.builtin".into(),
    ])?;
    let tree = work.join("modloop/modules");
    let versions: Vec<String> = std::fs::read_dir(&tree)
        .map_err(|e| format!("cannot read {}: {e}", tree.display()))?
        .filter_map(std::result::Result::ok)
        .filter(|e| e.path().join("modules.dep").exists())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let [version] = &versions[..] else {
        return Err(format!(
            "{MODLOOP} holds the modules of {versions:?}, not of one kernel"
        ));
    };
    let read = |file: &str| {
        let path = tree.join(version).join(file);
        std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))
    };
    let text = |file: &str| read(file).map(|b| String::from_utf8_lossy(&b).into_owned());
    let order = load_order(wanted, &text("modules.dep")?, &text("modules.builtin")?).map_err(
        |missing| {
            format!("{lists} name {missing:?}, which kernel {version} neither has as a module nor builds in")
        },
    )?;
    extract(
        &order
            .iter()
            .map(|path| format!("modules/{version}/{path}"))
            .collect::<Vec<_>>(),
    )?;
    let modules = order
        .iter()
        .map(|path| Ok((module_file(path), unpack_module(path, read(path)?, work)?)))
        .collect::<Result<_>>()?;
    Ok((version.clone(), modules))
}

/// A module as the kernel loads it: gunzipped when Alpine ships it gzipped.
fn unpack_module(path: &str, data: Vec<u8>, work: &Path) -> Result<Vec<u8>> {
    match path.rsplit('.').next() {
        Some("ko") => Ok(data),
        Some("gz") => gunzip(work, &data),
        _ => Err(format!(
            "{path}: a module compressed in a way this build does not unpack"
        )),
    }
}

/// What `gzip` with `flags` makes of `data`, in a file of `name`: GNU's
/// and macOS's each refuse some names, though not these.
fn gzip_with(work: &Path, flags: &str, name: &str, data: &[u8]) -> Result<Vec<u8>> {
    let file = work.join(name);
    std::fs::write(&file, data).map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    let out = Cmd::new("gzip", work).args([flags, name]).output()?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(format!(
            "`gzip {flags}` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// `-n`: no name and no time, so that the same bytes give the same.
fn gzip(work: &Path, data: &[u8]) -> Result<Vec<u8>> {
    gzip_with(work, "-9nc", "plain", data)
}

fn gunzip(work: &Path, data: &[u8]) -> Result<Vec<u8>> {
    gzip_with(work, "-dc", "packed.gz", data)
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

/// The initramfs's directories and `files`, sorted by path, as a newc cpio
/// archive, owned by root, with no time: the same files give the same bytes.
fn cpio(files: &[File]) -> Vec<u8> {
    let mut entries: Vec<(&str, u32, &[u8])> = DIRECTORIES
        .iter()
        .map(|dir| (*dir, 0o040_755, &[][..]))
        .chain(files.iter().map(|f| (&f.path[..], f.mode, &f.data[..])))
        .collect();
    entries.sort_unstable();
    let mut buf = Vec::new();
    for (i, (path, mode, data)) in entries.into_iter().enumerate() {
        cpio_entry(&mut buf, i + 1, mode, path, data);
    }
    cpio_entry(&mut buf, 0, 0, "TRAILER!!!", &[]);
    buf
}

/// One newc entry: its header, its name and its data, each padded to four
/// bytes.
fn cpio_entry(buf: &mut Vec<u8>, ino: usize, mode: u32, name: &str, data: &[u8]) {
    let namesize = name.len() + 1;
    let _ = write!(
        Hex(buf),
        "070701{ino:08x}{mode:08x}{:08x}{:08x}00000001{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{namesize:08x}{:08x}",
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

/// What an appliance is made of, for its manifest.
struct Built<'a> {
    pins: &'a Arch,
    /// The kernel's version, as its modules' directory names it.
    linux: &'a str,
    /// The kernel as Alpine ships it.
    shipped: &'a [u8],
    /// Whether `kernel` was unpacked from it.
    unpacked: bool,
    kernel: &'a [u8],
    initramfs: &'a [u8],
    files: &'a [File],
    /// The source of the kernel and the offer of it ([`source::offer`]).
    offer: &'a str,
}

/// The manifest's last words, without which it was cut short.
pub(crate) const MANIFEST_END: &str = "  }\n}\n";

/// The manifest's words for its architecture, which [`verify`] looks for.
fn arch_entry(arch: &str) -> String {
    format!(r#""arch": "{arch}""#)
}

/// The manifest's words for one of the two files, which [`verify`] looks for.
pub(crate) fn file_entry(file: &str, size: u64, sha256: &str) -> String {
    format!(
        r#""file": "{file}",
    "size": {size},
    "sha256": "{sha256}""#
    )
}

/// Holds the appliance of `arch` in `dir` to the manifest beside it, and
/// returns the manifest's own sha256. The files may come from another
/// machine's build, so a missing one, one of another build and one cut
/// short are each refused by name. The manifest is this file's own writing
/// ([`manifest`]), so its words are looked for and not parsed.
fn verify(dir: &Path, arch: &str, sha256: impl Fn(&Path) -> Result<String>) -> Result<String> {
    let kind = Kind {
        name: arch,
        files: &FILES,
        build: "cargo xtask appliance build",
        what: "appliance",
    };
    verify_files(dir, arch, &kind, sha256)
}

/// What one kind of appliance is, for [`verify_files`]: the directory and
/// artifact name, its files (the manifest last), and its build command.
pub(crate) struct Kind<'a> {
    pub name: &'a str,
    pub files: &'a [&'a str],
    pub build: &'a str,
    pub what: &'a str,
}

/// [`verify`] for any kind of appliance: every file of `kind` but the
/// manifest is held to the manifest's entry for it.
pub(crate) fn verify_files(
    dir: &Path,
    arch: &str,
    kind: &Kind,
    sha256: impl Fn(&Path) -> Result<String>,
) -> Result<String> {
    let at = |name: &str| format!("target/appliance/{}/{name}", kind.name);
    let count = ["", "one", "two", "three", "four", "five"]
        .get(kind.files.len())
        .copied()
        .unwrap_or("all");
    if let Some(missing) = kind.files.iter().find(|f| !dir.join(f).is_file()) {
        return Err(format!(
            "{} is not there: take the {count} files of CI's artifact appliance-{} (CONTRIBUTING.md, \"The appliance\"), or run `{}`",
            at(missing),
            kind.name,
            kind.build
        ));
    }
    let path = dir.join("manifest.json");
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {e}", at("manifest.json")))?;
    if !text.contains(&arch_entry(arch)) || !text.ends_with(MANIFEST_END) {
        return Err(format!(
            "{} is not the whole manifest of an {arch} {}",
            at("manifest.json"),
            kind.what
        ));
    }
    for name in kind.files.iter().filter(|f| **f != "manifest.json") {
        let file = dir.join(name);
        let size = std::fs::metadata(&file)
            .map_err(|e| format!("cannot read {}: {e}", at(name)))?
            .len();
        let sum = sha256(&file)?;
        if !text.contains(&file_entry(name, size, &sum)) {
            return Err(format!(
                "{} is not the file the manifest.json beside it describes: it has {size} bytes and the sha256 {sum}; the {count} files are of one build, so take or build all {count} again",
                at(name)
            ));
        }
    }
    sha256(&path)
}

/// The sha256 a manifest gives the relay in the initramfs, and whether it is
/// `arch`'s and describes `files`, each a name, a size and a sha256: what a
/// release holds its images to. `None` when it gives no relay.
pub fn described<'a>(
    text: &'a str,
    arch: &str,
    files: &[(&str, u64, &str)],
) -> Option<(&'a str, bool)> {
    let (_, relay) = text.split_once(r#""path": "sbin/relay", "#)?;
    let (_, sum) = relay.split_once(r#""sha256": ""#)?;
    let same = text.contains(&arch_entry(arch))
        && files
            .iter()
            .all(|(name, size, sha256)| text.contains(&file_entry(name, *size, sha256)));
    Some((sum.split('"').next()?, same))
}

/// The appliance's manifest: every key always there. No string in it needs
/// escaping but the offer's line ends: `release::version`, the pins and the
/// offer hold no quote, backslash or other control character, and the paths
/// are the build's own.
fn manifest(b: &Built, digest: impl Fn(&[u8]) -> Result<String>) -> Result<String> {
    let files: Vec<String> = b
        .files
        .iter()
        .map(|f| {
            Ok(format!(
                r#"      {{ "path": "{}", "size": {}, "sha256": "{}",
        "origin": "{}" }}"#,
                f.path,
                f.data.len(),
                digest(&f.data)?,
                f.origin
            ))
        })
        .collect::<Result<_>>()?;
    Ok(format!(
        r#"{{
  {arch},
  "distribution": {{ "name": "Alpine Linux", "release": "{release}" }},
  "kernel": {{
    {kernel},
    "package": "linux-virt",
    "version": "{linux}",
    "source": {{
      "url": "{url}",
      "sha256": "{tarball}",
      "path": "{KERNEL}",
      "path_sha256": "{shipped}"
    }},
    "unpacked": {unpacked},
    "license": "GPL-2.0-only",
    "source_offer": "{offer}"
  }},
  "initramfs": {{
    {initramfs},
    "directories": ["{directories}"],
    "files": [
{files}
    ]
{MANIFEST_END}"#,
        arch = arch_entry(&b.pins.name),
        release = b.pins.alpine,
        kernel = file_entry("vmlinuz", b.kernel.len() as u64, &digest(b.kernel)?),
        linux = b.linux,
        url = b.pins.netboot.url,
        tarball = b.pins.netboot.sha256,
        shipped = digest(b.shipped)?,
        unpacked = b.unpacked,
        offer = b.offer.replace('\n', "\\n"),
        initramfs = file_entry("initramfs", b.initramfs.len() as u64, &digest(b.initramfs)?),
        directories = DIRECTORIES.join(r#"", ""#),
        files = files.join(",\n"),
    ))
}

/// The plain `Image` in a kernel that is an EFI zboot image (aarch64's
/// `vmlinuz`), which qemu boots directly; `None` for any other, which it
/// boots as it is.
fn unpack_kernel(work: &Path, kernel: &[u8]) -> Result<Option<Vec<u8>>> {
    let Some((payload, compression)) = zboot_payload(kernel)? else {
        return Ok(None);
    };
    if compression != "gzip" {
        return Err(format!(
            "the kernel is an EFI zboot image compressed with {compression}, which this build does not unpack"
        ));
    }
    gunzip(work, payload).map(Some)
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
/// Alpine's latest stable release, checking each new sha256 by download.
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
    let mut new: Vec<Arch> = Vec::new();
    for p in &old {
        let releases = Cmd::new("curl", root)
            .args(["-sSfL", "--retry", "3"])
            .args([format!(
                "{MIRROR}/latest-stable/releases/{}/latest-releases.yaml",
                p.name
            )])
            .read()?;
        let release = latest_release(&releases)?;
        // A release's kernel is one for every architecture.
        let kernel = if release.version == p.alpine {
            (p.linux.clone(), p.source.clone())
        } else if let Some(done) = new.iter().find(|n| n.alpine == release.version) {
            (done.linux.clone(), done.source.clone())
        } else {
            source::fetch(&cache, &release.version)?
        };
        let mut next = updated(p, &release, kernel)?;
        // Checked against the sha256 the release file gives.
        if next.netboot != p.netboot {
            fetch(&cache, &next.netboot)?;
        }
        // The stub moves with the release: to the newest build of its
        // package in the release's branch, which Alpine's index names. The
        // index gives no sha256 of the package file, so the download does.
        if p.efistub.is_some() {
            let (stub, commit) = hyperv::latest_efistub(root, &cache, &next.alpine)?;
            // Its source is by the recipe at the commit the package names,
            // which the offer links, so it moves with the package alone: one
            // Alpine has built again since the release is as good as another.
            if p.efistub.as_ref() != Some(&stub) {
                let version = hyperv::efistub_version(&stub.url, &next.alpine)?;
                next.efistub_source = source::fetch_stub(&cache, &commit, &version)?;
            }
            next.efistub = Some(stub);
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

/// A release as Alpine's latest-releases.yaml gives it: the version, and
/// the netboot tarball's sha256.
#[derive(Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub netboot_sha256: String,
}

/// The release latest-releases.yaml describes: its entry of the flavor
/// alpine-netboot.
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
    let netboot = entries
        .iter()
        .find(|e| e.get("flavor").map(String::as_str) == Some("alpine-netboot"))
        .ok_or("latest-releases.yaml has no alpine-netboot entry")?;
    let version = netboot.get("version").cloned().unwrap_or_default();
    if point_release(&version).is_none() {
        return Err(format!(
            "latest-releases.yaml names the netboot {version:?}: a point release X.Y.Z is wanted"
        ));
    }
    Ok(Release {
        version,
        netboot_sha256: netboot.get("sha256").cloned().unwrap_or_default(),
    })
}

/// An architecture's pins moved to release, whose kernel's version and source
/// are `kernel`. A release older than the pinned one is an error.
pub fn updated(
    p: &Arch,
    release: &Release,
    (linux, source): (String, Vec<Download>),
) -> Result<Arch> {
    let (old, new) = (point_release(&p.alpine), point_release(&release.version));
    if new < old {
        return Err(format!(
            "Alpine's latest stable is {}, older than the pinned {}",
            release.version, p.alpine
        ));
    }
    Ok(Arch {
        name: p.name.clone(),
        alpine: release.version.clone(),
        netboot: Download {
            url: netboot_url(&release.version, &p.name),
            sha256: release.netboot_sha256.clone(),
        },
        // `update` moves both to the new release's branch.
        efistub: p.efistub.clone(),
        efistub_source: p.efistub_source.clone(),
        linux,
        source,
    })
}

/// `appliance check-update`: whether an update PR's whole diff is simple.
/// `base` and `head` are pins.toml at the trunk and at the PR's head, and
/// `changed` every file the PR changes. It is simple when pins.toml is the
/// only file changed, only its `[appliance]` tables differ, and in each
/// architecture Alpine moves to a higher point release of the same stable
/// branch, and its URLs change only in that version and its kernel's. Otherwise it says why
/// not, each reason on its own line.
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
    if b.alpine == h.alpine && b.netboot.sha256 != h.netboot.sha256 {
        why.push("the netboot tarball changes its sha256 with no version change".into());
    }
    // The stub is part of the release: it may move with it, and pins()
    // holds its URL to the release's branch. Alone, with no release moving,
    // the version check above says so.
    if let (Some(bs), Some(hs)) = (&b.efistub, &h.efistub)
        && bs.url == hs.url
        && bs.sha256 != hs.sha256
    {
        why.push("the efistub package changes its sha256 with no version change".into());
    }
    if b.alpine == h.alpine && b.linux != h.linux {
        why.push("the kernel's version changes with no version change of Alpine".into());
    }
    // A file that keeps its URL keeps its bytes: neither kernel.org nor a tag
    // of systemd replaces one.
    for (what, before, after) in [
        ("kernel", &b.source, &h.source),
        ("stub", &b.efistub_source, &h.efistub_source),
    ] {
        if after
            .iter()
            .any(|f| before.iter().any(|o| o.url == f.url && o != f))
        {
            why.push(format!(
                "a file of the {what}'s source changes its sha256 and keeps its url"
            ));
        }
    }
    // pins() holds every URL to the one Alpine's layout gives its name and
    // version, and each source's to its kernel's or stub's, so a URL that changes in more than its version (a host, a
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

    /// An architecture's pins; `x86_64`'s with the stub of its branch, at
    /// one build, whatever the release.
    fn arch(arch: &str, alpine: &str, sha: &str) -> Arch {
        stub(arch, alpine, sha, "262.2-r0", SHA_A)
    }

    fn stub(arch: &str, alpine: &str, sha: &str, efistub: &str, stub_sha: &str) -> Arch {
        Arch {
            name: arch.into(),
            alpine: alpine.into(),
            netboot: Download {
                url: netboot_url(alpine, arch),
                sha256: sha.into(),
            },
            efistub: (arch == hyperv::ARCH).then(|| Download {
                url: hyperv::efistub_url(alpine, efistub),
                sha256: stub_sha.into(),
            }),
            efistub_source: if arch == hyperv::ARCH {
                upstream(source::stub_version_urls(efistub), SHA_A)
            } else {
                Vec::new()
            },
            linux: "7.3.7".into(),
            source: source("7.3.7", SHA_A),
        }
    }

    /// The upstream files at `urls`, each with the sum `sha`.
    fn upstream(urls: Option<Vec<String>>, sha: &str) -> Vec<Download> {
        let file = |url| Download {
            url,
            sha256: sha.into(),
        };
        urls.unwrap().into_iter().map(file).collect()
    }

    /// The source of the kernel `linux`, each file with the sum `sha`.
    fn source(linux: &str, sha: &str) -> Vec<Download> {
        upstream(source::urls(linux), sha)
    }

    fn file(alpine: &str, sha: &str) -> String {
        let text = format!(
            "[toolchains]\nhost = \"1.100.1\"\n\n{}",
            render(&[arch("x86_64", alpine, sha), arch("aarch64", alpine, sha),])
        );
        text
    }

    fn check(base: &str, head: &str, changed: &[&str]) -> Vec<String> {
        let changed: Vec<String> = changed.iter().map(|s| (*s).to_string()).collect();
        check_update(base, head, &changed).err().unwrap_or_default()
    }

    #[test]
    fn rendered_pins_read_back() {
        let doc: Table = file("3.25.0", SHA_A).parse().unwrap();
        let p = pins(&doc).unwrap();
        assert_eq!(p[0], arch("x86_64", "3.25.0", SHA_A));
        assert_eq!(
            p[0].netboot.url,
            "https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/x86_64/alpine-netboot-3.25.0-x86_64.tar.gz"
        );
        assert_eq!(p[1], arch("aarch64", "3.25.0", SHA_A));
    }

    // The keys of an image made of Alpine's userland: nothing of it is
    // fetched any more, and a pin nothing reads would say otherwise.
    #[test]
    fn the_pins_of_a_userland_are_refused() {
        for key in ["minirootfs = \"x\"", "packages = []"] {
            let text = file("3.25.0", SHA_A).replacen(
                "alpine = \"3.25.0\"\n",
                &format!("alpine = \"3.25.0\"\n{key}\n"),
                1,
            );
            let err = pins(&text.parse().unwrap()).unwrap_err();
            // x86_64's exact keys now include the Hyper-V variant's stub;
            // the userland's keys are refused all the same.
            assert!(
                err.contains("[appliance.x86_64] has the keys")
                    && err.contains(
                        "it has exactly {\"alpine\", \"efistub\", \"efistub_source\", \"linux\", \"netboot\", \"source\"}"
                    ),
                "{err}"
            );
        }
    }

    /// The stub is `x86_64`'s alone, of the release's own branch, in
    /// Alpine's layout.
    #[test]
    fn the_stub_is_x86_64s_and_of_its_releases_branch() {
        let text = file("3.25.0", SHA_A);
        let aarch64 = text.replace(
            "[appliance.aarch64]\nalpine = \"3.25.0\"\n",
            &format!(
                "[appliance.aarch64]\nalpine = \"3.25.0\"\nefistub = {{ url = \"{}\", sha256 = \"{SHA_A}\" }}\n",
                hyperv::efistub_url("3.25.0", "262.2-r0")
            ),
        );
        let err = pins(&aarch64.parse().unwrap()).unwrap_err();
        assert!(err.contains("[appliance.aarch64] has the keys"), "{err}");
        let other = text.replace("v3.25/main/x86_64", "v3.24/main/x86_64");
        let err = pins(&other.parse().unwrap()).unwrap_err();
        assert!(err.contains("[appliance.x86_64] efistub: the url"), "{err}");
        let none = text.replace("\nefistub = ", "\n# efistub = ");
        let err = pins(&none.parse().unwrap()).unwrap_err();
        assert!(
            err.contains(
                "it has exactly {\"alpine\", \"efistub\", \"efistub_source\", \"linux\", \"netboot\", \"source\"}"
            ),
            "{err}"
        );
    }

    // The offer's links would lead to another stub's source, or to none.
    #[test]
    fn a_stub_s_source_that_is_not_its_package_s_is_refused() {
        let good = file("3.25.0", SHA_A);
        for (from, to, why) in [
            (
                "/tags/v262.2.tar.gz",
                "/tags/v262.1.tar.gz",
                "the files of systemd-efistub 262.2-r0",
            ),
            (
                "https://github.com/systemd/systemd/",
                "https://example.org/",
                "efistub_source url \"https://example.org/",
            ),
            (
                "efistub_source = [",
                "x = [",
                "pins.toml [appliance.x86_64] has no efistub_source",
            ),
        ] {
            let err = pins(&good.replacen(from, to, 1).parse().unwrap()).unwrap_err();
            assert!(err.contains(why), "{err}");
        }
    }

    /// The stub moves with the release, and is then still simple; alone, or
    /// with a new sha256 at its version, it is not.
    #[test]
    fn the_stub_is_part_of_the_release() {
        let render = |x86: Arch| {
            format!(
                "[toolchains]\nhost = \"1.100.1\"\n\n{}",
                super::render(&[x86, arch("aarch64", "3.25.1", SHA_B)])
            )
        };
        let base = file("3.25.0", SHA_A);
        let both = render(stub("x86_64", "3.25.1", SHA_B, "262.3-r0", SHA_B));
        assert_eq!(check(&base, &both, &["pins.toml"]), Vec::<String>::new());
        let resummed = render(stub("x86_64", "3.25.1", SHA_B, "262.2-r0", SHA_B));
        assert_eq!(
            check(&base, &resummed, &["pins.toml"]),
            ["x86_64: the efistub package changes its sha256 with no version change"]
        );
        let alone = format!(
            "[toolchains]\nhost = \"1.100.1\"\n\n{}",
            super::render(&[
                stub("x86_64", "3.25.0", SHA_A, "262.3-r0", SHA_B),
                arch("aarch64", "3.25.0", SHA_A)
            ])
        );
        let why = check(&base, &alone, &["pins.toml"]);
        assert!(
            why.iter().any(
                |w| w.contains("x86_64: Alpine 3.25.0 to 3.25.0 is not a higher point release")
            ),
            "{why:?}"
        );
    }

    #[test]
    fn a_point_release_is_simple() {
        let base = file("3.25.0", SHA_A);
        let head = file("3.25.1", SHA_B);
        assert_eq!(check(&base, &head, &["pins.toml"]), Vec::<String>::new());
    }

    // The offer's links would lead to another kernel's source, or to none.
    #[test]
    fn a_source_that_is_not_its_kernel_s_is_refused() {
        let good = file("3.25.0", SHA_A);
        for (from, to, why) in [
            (
                "linux = \"7.3.7\"",
                "linux = \"7.3.8\"",
                "the files of Linux 7.3.8",
            ),
            (
                "linux = \"7.3.7\"",
                "linux = \"7.3\"",
                "not a kernel version",
            ),
            (
                "/patch-7.3.7.xz",
                "/patch-7.3.6.xz",
                "the files of Linux 7.3.7",
            ),
            (
                "https://cdn.kernel.org/",
                "https://example.org/",
                "is not under",
            ),
        ] {
            let err = pins(&good.replacen(from, to, 1).parse().unwrap()).unwrap_err();
            assert!(err.contains(why), "{err}");
        }
    }

    #[test]
    fn a_changed_source_is_simple_only_with_its_kernel() {
        let render_with = |alpine: &str, linux: &str, sha: &str| {
            let moved = |name| Arch {
                linux: linux.into(),
                source: source(linux, sha),
                ..arch(name, alpine, SHA_A)
            };
            render(&[moved("x86_64"), moved("aarch64")])
        };
        let base = render_with("3.25.0", "7.3.7", SHA_A);
        // The tarball of 7.3 keeps its URL, so it keeps its sum too.
        let mut next = render_with("3.25.1", "7.3.9", SHA_A);
        next = next.replace(
            &format!("patch-7.3.9.xz\", sha256 = \"{SHA_A}"),
            &format!("patch-7.3.9.xz\", sha256 = \"{SHA_B}"),
        );
        assert_eq!(check(&base, &next, &["pins.toml"]), Vec::<String>::new());
        let why = check(
            &base,
            &render_with("3.25.1", "7.3.9", SHA_B),
            &["pins.toml"],
        );
        assert!(why.iter().any(|w| w.contains("keeps its url")), "{why:?}");
        let why = check(
            &base,
            &render_with("3.25.0", "7.3.9", SHA_A),
            &["pins.toml"],
        );
        assert!(
            why.iter()
                .any(|w| w.contains("the kernel's version changes with no version change")),
            "{why:?}"
        );
    }

    // GitHub's file of a systemd tag, by the same rule as kernel.org's.
    #[test]
    fn a_changed_source_of_the_same_stub_is_not_simple() {
        let base = file("3.25.0", SHA_A);
        let url = "tags/v262.2.tar.gz\", sha256 = \"";
        let head =
            file("3.25.1", SHA_B).replace(&format!("{url}{SHA_A}"), &format!("{url}{SHA_B}"));
        assert_eq!(
            check(&base, &head, &["pins.toml"]),
            ["x86_64: a file of the stub's source changes its sha256 and keeps its url"]
        );
    }

    #[test]
    fn a_new_stable_branch_is_not_simple() {
        let base = file("3.25.0", SHA_A);
        let head = file("3.26.0", SHA_B);
        let why = check(&base, &head, &["pins.toml"]);
        assert!(
            why.iter()
                .any(|w| w.contains("x86_64: Alpine 3.25.0 to 3.26.0 is a new stable branch")),
            "{why:?}"
        );
    }

    #[test]
    fn a_lower_version_is_not_simple() {
        let base = file("3.25.1", SHA_A);
        let head = file("3.25.0", SHA_B);
        let why = check(&base, &head, &["pins.toml"]);
        assert!(
            why.iter()
                .any(|w| w.contains("3.25.1 to 3.25.0 is not a higher point release")),
            "{why:?}"
        );
    }

    #[test]
    fn a_changed_host_is_not_simple() {
        let base = file("3.25.0", SHA_A);
        let head = file("3.25.1", SHA_B).replace(
            "https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/x86_64/",
            "https://mirror.example/alpine/v3.25/releases/x86_64/",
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
        let base = file("3.25.0", SHA_A);
        let same = file("3.25.0", SHA_B);
        let why = check(&base, &same, &["pins.toml"]);
        assert!(
            why.iter().any(
                |w| w.contains("the netboot tarball changes its sha256 with no version change")
            ),
            "{why:?}"
        );
        // One architecture's alone, beside a real update of the other's.
        let half = format!(
            "[toolchains]\nhost = \"1.100.1\"\n\n{}",
            render(&[
                arch("x86_64", "3.25.1", SHA_B),
                arch("aarch64", "3.25.0", SHA_B),
            ])
        );
        let why = check(&base, &half, &["pins.toml"]);
        assert!(
            why.iter().all(|w| w.starts_with("aarch64: ")) && why.len() == 2,
            "{why:?}"
        );
    }

    #[test]
    fn a_second_changed_file_is_not_simple() {
        let base = file("3.25.0", SHA_A);
        let head = file("3.25.1", SHA_B);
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
        let base = file("3.25.0", SHA_A);
        let head = file("3.25.1", SHA_B).replace("1.100.1", "1.100.2");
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

    #[test]
    fn update_moves_to_the_latest_release() {
        let release = latest_release(RELEASES).unwrap();
        assert_eq!(release.version, "3.25.1");
        let kernel = ("7.3.9".to_string(), source("7.3.9", SHA_B));
        let new = updated(&arch("x86_64", "3.25.0", SHA_A), &release, kernel.clone()).unwrap();
        let (linux, source) = kernel;
        assert_eq!(
            new,
            Arch {
                linux,
                source,
                ..arch("x86_64", "3.25.1", &"c".repeat(64))
            }
        );
    }

    #[test]
    fn update_refuses_an_older_release() {
        let release = latest_release(RELEASES).unwrap();
        assert_eq!(
            updated(
                &arch("x86_64", "3.25.2", SHA_A),
                &release,
                ("7.3.9".into(), Vec::new())
            )
            .unwrap_err(),
            "Alpine's latest stable is 3.25.1, older than the pinned 3.25.2"
        );
    }

    #[test]
    fn update_rewrites_only_the_appliance_tables() {
        let text = file("3.25.0", SHA_A);
        let new = [
            arch("x86_64", "3.25.1", SHA_B),
            arch("aarch64", "3.25.1", SHA_B),
        ];
        let out = replace_appliance(&text, &new).unwrap();
        assert!(out.starts_with("[toolchains]\nhost = \"1.100.1\"\n\n# The appliance's inputs"));
        let doc: Table = out.parse().unwrap();
        assert_eq!(pins(&doc).unwrap(), new);
        assert!(replace_appliance("[toolchains]\n", &new).is_err());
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

    #[test]
    fn the_modules_are_one_list_with_comments() {
        assert_eq!(
            module_names("# why\nvirtio_net\n\nnf_tables # the tables\n"),
            ["virtio_net", "nf_tables"]
        );
    }

    fn files() -> Vec<File> {
        [
            ("init", 0o100_755, &b"\x7fELF init"[..]),
            ("lib/modules/load-order", 0o100_644, b"virtio_net.ko\n"),
            ("lib/modules/virtio_net.ko", 0o100_644, b"\x7fELF"),
            ("sbin/relay", 0o100_755, b"\x7fELF relay, longer"),
        ]
        .map(|(path, mode, data)| File {
            path: path.into(),
            mode,
            data: data.into(),
            origin: format!("the origin of {path}"),
        })
        .into()
    }

    /// The entries of a newc archive, in order: each one's path, mode and
    /// data. It holds each header to root's, with no time, and each number
    /// it reads.
    fn read_cpio(mut archive: &[u8]) -> Vec<(String, u32, Vec<u8>)> {
        let mut entries = Vec::new();
        loop {
            assert_eq!(&archive[..6], b"070701");
            let field = |i: usize| {
                let hex = std::str::from_utf8(&archive[6 + 8 * i..14 + 8 * i]).unwrap();
                u32::from_str_radix(hex, 16).unwrap()
            };
            let (mode, size, name) = (field(1), field(6) as usize, field(11) as usize);
            assert_eq!([field(2), field(3), field(5)], [0, 0, 0], "uid, gid, time");
            let path = String::from_utf8(archive[110..109 + name].to_vec()).unwrap();
            assert_eq!(archive[109 + name], 0);
            let data = (110 + name).next_multiple_of(4);
            if path == "TRAILER!!!" {
                assert_eq!(archive.len(), data);
                return entries;
            }
            entries.push((path, mode, archive[data..data + size].to_vec()));
            archive = &archive[(data + size).next_multiple_of(4)..];
        }
    }

    // What the manifest says of the initramfs is what is in it: read back,
    // the archive has the manifest's directories and files, no other, with
    // the sizes and sums it gives them.
    #[test]
    fn the_manifest_is_the_initramfs_read_back() {
        // Any function of the bytes alone tells whether the sums agree.
        let sum = |data: &[u8]| {
            let sum = data
                .iter()
                .fold(7u64, |h, b| h.wrapping_mul(31).wrapping_add(u64::from(*b)));
            Ok(format!("{sum:064x}"))
        };
        let files = files();
        let archive = cpio(&files);
        let pins = arch("aarch64", "3.25.0", SHA_A);
        let text = manifest(
            &Built {
                pins: &pins,
                linux: "6.18.1-0-virt",
                shipped: b"zboot",
                unpacked: true,
                kernel: b"image",
                initramfs: &archive,
                files: &files,
                offer: "the terms\n\n- the source",
            },
            sum,
        )
        .unwrap();

        let entries = read_cpio(&archive);
        let mut sorted = entries.clone();
        sorted.sort();
        assert_eq!(entries, sorted);
        let (dirs, regular): (Vec<_>, Vec<_>) =
            entries.iter().partition(|(_, mode, _)| *mode == 0o040_755);
        let dirs: Vec<String> = dirs.iter().map(|(p, _, _)| format!("\"{p}\"")).collect();
        let listed: Vec<String> = regular
            .iter()
            .map(|(path, _, data)| {
                format!(
                    "      {{ \"path\": \"{path}\", \"size\": {}, \"sha256\": \"{}\",\n        \"origin\": \"the origin of {path}\" }}",
                    data.len(),
                    sum(data).unwrap()
                )
            })
            .collect();
        assert_eq!(regular.len(), files.len());
        assert!(
            text.contains(&format!(
                "    \"directories\": [{}],\n    \"files\": [\n{}\n    ]\n",
                dirs.join(", "),
                listed.join(",\n")
            )),
            "{text}"
        );
        assert!(text.contains(&format!(
            "\"file\": \"initramfs\",\n    \"size\": {},\n    \"sha256\": \"{}\"",
            archive.len(),
            sum(&archive).unwrap()
        )));
        // The offer is one JSON string.
        assert!(text.contains(r#""source_offer": "the terms\n\n- the source""#));
        assert!(text.contains(&format!("\"path_sha256\": \"{}\"", sum(b"zboot").unwrap())));
    }

    /// A file's sum for the tests of [`verify`], which needs no tool of the
    /// host's: its bytes as text.
    fn text_of(path: &Path) -> Result<String> {
        std::fs::read_to_string(path).map_err(|e| e.to_string())
    }

    /// An appliance as `build` writes it, in a directory of its own.
    fn written(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xtask-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let text = manifest(
            &Built {
                pins: &arch("aarch64", "3.25.0", SHA_A),
                linux: "6.18.1-0-virt",
                shipped: b"zboot",
                unpacked: true,
                kernel: b"image",
                initramfs: b"archive",
                files: &files(),
                offer: "the offer",
            },
            |data| Ok(String::from_utf8_lossy(data).into_owned()),
        )
        .unwrap();
        for (file, data) in FILES
            .into_iter()
            .zip([&b"image"[..], b"archive", text.as_bytes()])
        {
            std::fs::write(dir.join(file), data).unwrap();
        }
        dir
    }

    // An image built elsewhere is booted only as its build left it: a file
    // gone, changed at the same size, cut short, or beside another
    // architecture's manifest is refused, and the refusal names it.
    #[test]
    fn an_appliance_unlike_its_manifest_is_refused_by_name() {
        let dir = written("appliance-verify");
        assert_eq!(
            verify(&dir, "aarch64", text_of),
            text_of(&dir.join("manifest.json"))
        );
        for (file, good, bad) in [
            ("vmlinuz", &b"image"[..], &b"imagf"[..]),
            ("initramfs", b"archive", b"archiv"),
        ] {
            std::fs::write(dir.join(file), bad).unwrap();
            let err = verify(&dir, "aarch64", text_of).unwrap_err();
            assert!(
                err.starts_with(&format!("target/appliance/aarch64/{file} is not the file")),
                "{err}"
            );
            std::fs::write(dir.join(file), good).unwrap();
        }
        let err = verify(&dir, "x86_64", text_of).unwrap_err();
        assert!(
            err.contains("manifest.json is not the whole manifest of an x86_64 appliance"),
            "{err}"
        );
        let whole = std::fs::read(dir.join("manifest.json")).unwrap();
        std::fs::write(dir.join("manifest.json"), &whole[..whole.len() - 3]).unwrap();
        let err = verify(&dir, "aarch64", text_of).unwrap_err();
        assert!(
            err.contains("manifest.json is not the whole manifest of an aarch64 appliance"),
            "{err}"
        );
        std::fs::write(dir.join("manifest.json"), whole).unwrap();
        for file in FILES {
            let data = std::fs::read(dir.join(file)).unwrap();
            std::fs::remove_file(dir.join(file)).unwrap();
            let err = verify(&dir, "aarch64", text_of).unwrap_err();
            assert!(
                err.starts_with(&format!("target/appliance/aarch64/{file} is not there")),
                "{err}"
            );
            std::fs::write(dir.join(file), data).unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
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
