//! `cargo xtask release`: a release of the relay as buildwarden-specs'
//! relay-release-forms gives it, a directory with one binary for each
//! platform, the appliance of each as the shape `linux-vm/v1`
//! (relay-shape-linux-vm), the appliance's Hyper-V variant as the shape
//! `hyperv-vm/v1` (relay-shape-hyperv-vm), the container image of each as
//! the shape `oci-image/v1` (relay-shape-oci-image), and the manifest
//! `relay-release.json` that describes them.
//! `.github/workflows/release.yml` makes one from a tag; an operator makes
//! one of their own build with the same commands.
//!
//! `release manifest <dir> [-image <repository>]` writes the manifest of the
//! binaries and the images in a directory; with `-image`, each container
//! image's entry names it in that repository too, by digest. Nothing in it is written by hand: the sizes and digests are
//! the files', the version is `RELAY_VERSION` ([`version`]), and the
//! specifications are the pins of `conformance/*/go.mod`.
//! `release check <dir>` runs the suites that check a release on one.
//! `release check-tag <tag>`, the workflow's, refuses a tag that may not
//! make one.

use std::path::Path;

use crate::Result;
use crate::cmd::Cmd;
use crate::conformance::{
    LEDGER, LEDGER_SPECS, RELEASE_SUITES, SPECS, build_suite, ledger_version, pseudo_commit, suites,
};

/// The manifest's file name (FORM-1).
const MANIFEST: &str = "relay-release.json";

/// The branch a release is tagged on, and the one a pre-release is.
const MAIN: &str = "main";
const PROGRAM: &str = "program/componentization";

/// A platform the relay is released for, and the modes its binary runs.
struct Platform {
    os: &'static str,
    arch: &'static str,
    modes: &'static [&'static str],
}

/// Every platform of a release. Linux alone: elsewhere the relay refuses to
/// run.
const PLATFORMS: [Platform; 2] = [
    Platform {
        os: "linux",
        arch: "amd64",
        modes: &["container", "vm"],
    },
    Platform {
        os: "linux",
        arch: "arm64",
        modes: &["container", "vm"],
    },
];

impl Platform {
    /// Its binary's file name in a release.
    fn file(&self) -> String {
        format!("relay_{}_{}", self.os, self.arch)
    }

    /// The file name in a release of its image's file of `role`.
    fn image_file(&self, role: &str) -> String {
        let suffix = if role == CONTENTS { ".json" } else { "" };
        format!("linux-vm_{}_{role}{suffix}", self.arch)
    }

    /// The file name in a release of its container image, an OCI image
    /// layout in a tar file (relay-shape-oci-image).
    fn oci_file(&self) -> String {
        format!("oci-image_{}.tar", self.arch)
    }

    /// Its architecture, as the appliance's build names it.
    fn alpine_arch(&self) -> &'static str {
        match self.arch {
            "arm64" => "aarch64",
            _ => "x86_64",
        }
    }
}

/// The shape an appliance is released as, and the files' roles in it
/// (relay-shape-linux-vm): the build's `vmlinuz`, `initramfs` and
/// `manifest.json`. The last is optional, and this project's releases carry
/// it.
const SHAPE: &str = "linux-vm/v1";
const KERNEL: &str = "kernel";
const INITRAMFS: &str = "initramfs";
const CONTENTS: &str = "contents";
const ROLES: [&str; 3] = [KERNEL, INITRAMFS, CONTENTS];

/// The shape the appliance's Hyper-V variant is released as, for `amd64`
/// alone, and the files' roles in it (relay-shape-hyperv-vm): the build's
/// `appliance.vhdx` and `manifest.json`. The last is optional, as the other
/// shape's.
const HYPERV_SHAPE: &str = "hyperv-vm/v1";
const HYPERV_ARCH: &str = "amd64";
const DISK: &str = "disk";
const HYPERV_ROLES: [&str; 2] = [DISK, CONTENTS];

/// The file name in a release of the Hyper-V variant's file of `role`.
fn hyperv_file(role: &str) -> String {
    let suffix = if role == CONTENTS { ".json" } else { ".vhdx" };
    format!("hyperv-vm_{HYPERV_ARCH}_{role}{suffix}")
}

/// The shape a container image is released as, and its one file's role
/// (relay-shape-oci-image). The entry states no memory: its relay is the
/// binary, whose entry would.
const OCI_SHAPE: &str = "oci-image/v1";
const ARCHIVE: &str = "archive";

/// The least memory an image runs in, which every test boots it with: the
/// conformance targets', `appliance check`'s and the shape's suite, which
/// reads it from the manifest.
const MEMORY_MIB: u32 = 512;

/// The version the relay is built as and a manifest gives: `RELAY_VERSION`,
/// which the relay reads when it is compiled (`crates/relay/src/lib.rs`), or
/// `dev` for a build that is no release.
pub fn version() -> Result<String> {
    match std::env::var("RELAY_VERSION") {
        Ok(version) => check_version(version),
        Err(std::env::VarError::NotPresent) => Ok("dev".into()),
        Err(e) => Err(format!("RELAY_VERSION: {e}")),
    }
}

/// `version`, when it is one: it is a word of the relay's start line and a
/// string of the manifest, and needs no quoting in either.
fn check_version(version: String) -> Result<String> {
    let fits = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_');
    if version.is_empty() || version.len() > 255 || !version.chars().all(fits) {
        return Err(format!(
            "RELAY_VERSION={version:?} is not a version: give 1 to 255 ASCII letters, digits and .-+_, or unset it for a build that is no release"
        ));
    }
    Ok(version)
}

/// The version a tag releases and the branch its commit must be on:
/// `vX.Y.Z-dev.N` and `vX.Y.Z-rc.N`, N from 1, are pre-releases on the
/// program trunk, and `vX.Y.Z` is a release on main. X is 1 or more: the
/// image's tag is the release's own, and the v0 tags of
/// ghcr.io/buildwarden/relay are the Go relay's.
fn parse_tag(tag: &str) -> Result<(&str, &'static str)> {
    let (version, branch) = parse_form(tag)?;
    if version.starts_with("0.") {
        return Err(format!(
            "the tag {tag} makes no release: the relay's versions start at v1.0.0, and the v0 tags of {PACKAGE} are the Go relay's"
        ));
    }
    Ok((version, branch))
}

/// The package this project's releases push their image to, named in the
/// refusal of a v0 tag. `release manifest` names it only when `-image` does.
const PACKAGE: &str = "ghcr.io/buildwarden/relay";

/// The version and branch of a tag of the release's form, of any version.
fn parse_form(tag: &str) -> Result<(&str, &'static str)> {
    let number = |s: &str| {
        !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) && (s == "0" || !s.starts_with('0'))
    };
    let parsed = tag.strip_prefix('v').and_then(|version| {
        let (release, branch) = match version.split_once('-') {
            None => (version, MAIN),
            Some((release, suffix)) => {
                let n = suffix
                    .strip_prefix("dev.")
                    .or_else(|| suffix.strip_prefix("rc."))?;
                if !number(n) || n == "0" {
                    return None;
                }
                (release, PROGRAM)
            }
        };
        let parts: Vec<&str> = release.split('.').collect();
        (parts.len() == 3 && parts.iter().all(|p| number(p))).then_some((version, branch))
    });
    parsed.ok_or_else(|| {
        format!("the tag {tag} makes no release: a release is vX.Y.Z on {MAIN}, and a pre-release vX.Y.Z-dev.N or vX.Y.Z-rc.N, N from 1, on {PROGRAM}")
    })
}

/// Refuses a tag that may not make a release: one of another form, one
/// whose commit is not on its branch, and one whose tree pins a
/// specification at a commit, since a release names released specifications.
pub fn check_tag(root: &Path, tag: &str) -> Result {
    let (version, branch) = parse_tag(tag)?;
    let commit = format!("refs/tags/{tag}^{{commit}}");
    let on = format!("refs/remotes/origin/{branch}");
    // Exit 1 says it is not an ancestor; any other failure says why itself.
    let ancestor = Cmd::new("git", root)
        .args(["merge-base", "--is-ancestor", &commit, &on])
        .output()?;
    match ancestor.status.code() {
        Some(0) => {}
        Some(1) => {
            return Err(format!(
                "the tag {tag} is not on {branch}: tag a commit of it"
            ));
        }
        _ => {
            return Err(format!(
                "cannot tell whether the tag {tag} is on {branch}: {}",
                String::from_utf8_lossy(&ancestor.stderr).trim()
            ));
        }
    }
    let pins = pins(root)?;
    let interim: Vec<&str> = pins.iter().filter_map(|p| p.interim.as_deref()).collect();
    if !interim.is_empty() {
        return Err(format!(
            "the tag {tag} names specifications that are not released; pin each at its tag first:\n  {}",
            interim.join("\n  ")
        ));
    }
    println!(
        "release: {tag} is version {version}, on {branch}, with every specification at a release"
    );
    Ok(())
}

/// One specification the relay is held to, as its pin module gives it.
#[derive(Debug, PartialEq, Eq)]
struct Pin {
    /// `<directory>/<version>`, the manifest's form.
    spec: String,
    /// What in the module names a commit and not a release, if anything.
    interim: Option<String>,
}

/// The pin of each specification, in the order of their names: one for each
/// suite's module, and the ten of the ledger format's.
fn pins(root: &Path) -> Result<Vec<Pin>> {
    let dir = root.join("conformance");
    let read = |module: &str| {
        let file = dir.join(module).join("go.mod");
        std::fs::read_to_string(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))
    };
    let mut pins = Vec::new();
    for suite in suites(&dir)? {
        pins.push(pin(&suite, &read(&suite)?)?);
    }
    let ledger = read(LEDGER)?;
    for name in LEDGER_SPECS {
        pins.push(ledger_pin(name, &ledger)?);
    }
    // By name and then version: "/" sorts after the "-" in a longer name.
    pins.sort_by(|a, b| a.spec.split('/').cmp(b.spec.split('/')));
    Ok(pins)
}

/// The pin of one directory of the ledger format, in the go.mod of all ten.
fn ledger_pin(name: &str, go_mod: &str) -> Result<Pin> {
    let file = format!("conformance/{LEDGER}/go.mod");
    let version = ledger_version(go_mod, name)
        .ok_or_else(|| format!("{file} does not require {SPECS}/{name}"))?;
    Ok(Pin {
        spec: format!("{name}/{version}"),
        interim: pseudo_commit(version)
            .map(|commit| format!("{file} names {name} at commit {commit}")),
    })
}

fn pin(suite: &str, go_mod: &str) -> Result<Pin> {
    let mut own = None;
    let mut interim = None;
    for line in go_mod.lines() {
        let line = line.split("//").next().unwrap_or_default();
        let words: Vec<&str> = line.split_whitespace().collect();
        // Every module of the specifications beside a version, on a require
        // line or on either side of a replace line.
        for pair in words.windows(2) {
            let [module, version] = pair else { continue };
            let Some(directory) = module
                .strip_prefix(SPECS)
                .and_then(|rest| rest.strip_prefix('/'))
            else {
                continue;
            };
            if !version.starts_with('v') {
                continue;
            }
            if directory == suite {
                own.get_or_insert_with(|| format!("{directory}/{version}"));
            }
            if let Some(commit) = pseudo_commit(version) {
                interim.get_or_insert_with(|| {
                    format!("conformance/{suite}/go.mod names {directory} at commit {commit}")
                });
            }
        }
    }
    let spec = own.ok_or_else(|| {
        format!("conformance/{suite}/go.mod does not require its specification, {SPECS}/{suite}")
    })?;
    Ok(Pin { spec, interim })
}

/// A file of a release, as the manifest describes it.
struct File {
    name: String,
    size: u64,
    sha256: String,
}

impl File {
    fn read(dir: &Path, name: String) -> Result<Self> {
        let path = dir.join(&name);
        let size = std::fs::metadata(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?
            .len();
        let sha256 = crate::appliance::sha256(&path)?;
        Ok(Self { name, size, sha256 })
    }
}

/// A binary of a release.
struct Binary {
    platform: &'static Platform,
    file: File,
}

/// An image of a release: the shape it is, and its files, by role.
struct Image {
    shape: &'static str,
    platform: &'static Platform,
    files: Vec<(&'static str, File)>,
}

/// A container image of a release: its archive, and the digest of the image
/// manifest in it, by which `-image`'s repository names it.
struct Container {
    platform: &'static Platform,
    file: File,
    digest: String,
}

/// Writes `dir/relay-release.json` from the binaries `dir` holds, each under
/// its platform's file name, and the images beside them. An operator's
/// release may hold fewer than all of them (FORM-8), and no image; a file
/// that is none of them is refused, since the manifest would not name it.
/// With `repository`, the registry's repository the container images are,
/// or will be, pushed to, each one's entry names it there by its digest;
/// without, it names none, since an operator's build is in no registry
/// unless they say which.
pub fn write_manifest(root: &Path, dir: &Path, repository: Option<&str>) -> Result {
    if let Some(repository) = repository {
        check_repository(repository)?;
    }
    let version = version()?;
    let specs: Vec<String> = pins(root)?.into_iter().map(|p| p.spec).collect();
    let binaries = binaries(dir)?;
    let mut images = images(dir, &binaries)?;
    images.extend(hyperv_disk(dir, &binaries)?);
    let containers = containers(dir, &binaries)?;
    if repository.is_some() && containers.is_empty() {
        return Err(format!(
            "release: -image is given and {} holds no oci-image_<arch>.tar",
            dir.display()
        ));
    }
    let file = dir.join(MANIFEST);
    let text = manifest(
        &version,
        &specs,
        &binaries,
        &images,
        &containers,
        repository,
    );
    std::fs::write(&file, text).map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    println!(
        "release: wrote {} for version {version}: {}",
        file.display(),
        binaries
            .iter()
            .map(|b| b.file.name.clone())
            .chain(
                images
                    .iter()
                    .map(|i| format!("the shape {} for {}", i.shape, i.platform.arch))
            )
            .chain(
                containers
                    .iter()
                    .map(|c| format!("the shape {OCI_SHAPE} for {}", c.platform.arch))
            )
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(())
}

fn binaries(dir: &Path) -> Result<Vec<Binary>> {
    let known = || {
        PLATFORMS
            .iter()
            .map(Platform::file)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
        let name = entry.file_name();
        let of = |p: &Platform| {
            name == p.file().as_str()
                || name == p.oci_file().as_str()
                || ROLES.iter().any(|r| name == p.image_file(r).as_str())
        };
        let hyperv = HYPERV_ROLES.iter().any(|r| name == hyperv_file(r).as_str());
        if name != MANIFEST && !hyperv && !PLATFORMS.iter().any(of) {
            return Err(format!(
                "{} is no file of a release: its binaries are {}, and its images' files linux-vm_<arch>_kernel, linux-vm_<arch>_initramfs, linux-vm_<arch>_contents.json, {}, {} and oci-image_<arch>.tar",
                entry.path().display(),
                known(),
                hyperv_file(DISK),
                hyperv_file(CONTENTS)
            ));
        }
    }
    let mut binaries = Vec::new();
    for platform in &PLATFORMS {
        if dir.join(platform.file()).exists() {
            let file = File::read(dir, platform.file())?;
            binaries.push(Binary { platform, file });
        }
    }
    if binaries.is_empty() {
        return Err(format!(
            "{} holds no binary: put the relay there as one or more of {}",
            dir.display(),
            known()
        ));
    }
    Ok(binaries)
}

/// The images `dir` holds, whose binaries are `binaries`. A part of one, one
/// without its binary, and one whose contents say that it runs another relay
/// or is another build's are refused.
fn images(dir: &Path, binaries: &[Binary]) -> Result<Vec<Image>> {
    let mut images = Vec::new();
    for platform in &PLATFORMS {
        let arch = platform.arch;
        let mut files = Vec::new();
        for role in ROLES {
            if dir.join(platform.image_file(role)).exists() {
                files.push((role, File::read(dir, platform.image_file(role))?));
            }
        }
        let has = |role: &str| files.iter().find(|(r, _)| *r == role).map(|(_, f)| f);
        let Some((_, held)) = files.first() else {
            continue;
        };
        let (kernel, initramfs) = match (has(KERNEL), has(INITRAMFS)) {
            (Some(kernel), Some(initramfs)) => (kernel, initramfs),
            (kernel, _) => {
                let missing = if kernel.is_some() { INITRAMFS } else { KERNEL };
                return Err(format!(
                    "release: {} holds {} but not {}: an image has a kernel and an initramfs",
                    dir.display(),
                    held.name,
                    platform.image_file(missing)
                ));
            }
        };
        let Some(binary) = binaries.iter().find(|b| b.platform.arch == arch) else {
            return Err(format!(
                "release: {} holds the linux-vm image for {arch} but no {}: an image ships with its binary",
                dir.display(),
                platform.file()
            ));
        };
        // An image without contents says nothing here of the relay in it;
        // `release check` holds the relay itself to the binary either way.
        if let Some(contents) = has(CONTENTS) {
            let same = described(
                dir,
                contents,
                binary,
                "image",
                &[("vmlinuz", kernel), ("initramfs", initramfs)],
            )?;
            if !same {
                return Err(format!(
                    "release: {} does not describe the {} and {} beside it: take the three files of one build",
                    contents.name, kernel.name, initramfs.name
                ));
            }
        }
        images.push(Image {
            shape: SHAPE,
            platform,
            files,
        });
    }
    Ok(images)
}

/// Refuses a `-image` that is not a repository as the shape's `image` takes
/// one: `<registry>/<path>`, lowercase, with no tag and no digest, which the
/// entry's digest is added to.
fn check_repository(repository: &str) -> Result {
    let words = |p: &str, separators: &[char]| {
        !p.is_empty()
            && p.split(separators).all(|w| {
                !w.is_empty()
                    && w.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            })
    };
    let mut parts = repository.split('/');
    let registry = parts.next().unwrap_or_default();
    let (host, port) = registry.split_once(':').unwrap_or((registry, "1"));
    let path: Vec<&str> = parts.collect();
    let ok = words(host, &['.', '-'])
        && !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
        && !path.is_empty()
        && path.iter().all(|p| words(p, &['.', '_', '-']));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "release: -image {repository} is not a repository: give it as <registry>/<path>, with no tag and no digest"
        ))
    }
}

/// The container images `dir` holds, whose binaries are `binaries`. One
/// without its binary, and one that is not a layout of one image for its
/// platform, are refused. That the image is the binary alone is the shape's
/// suite's to check, which `release check` runs.
fn containers(dir: &Path, binaries: &[Binary]) -> Result<Vec<Container>> {
    let mut out = Vec::new();
    for platform in &PLATFORMS {
        let (name, arch) = (platform.oci_file(), platform.arch);
        let path = dir.join(&name);
        if !path.exists() {
            continue;
        }
        if !binaries.iter().any(|b| b.platform.arch == arch) {
            return Err(format!(
                "release: {} holds {name} but no {}: an image ships with its binary",
                dir.display(),
                platform.file()
            ));
        }
        let bytes =
            std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let digest = crate::oci::image_digest(&bytes, arch).map_err(|what| {
            format!(
                "release: {name} is not an OCI image layout of one image for linux/{arch}: {what}"
            )
        })?;
        let file = File::read(dir, name)?;
        out.push(Container {
            platform,
            file,
            digest,
        });
    }
    Ok(out)
}

/// The Hyper-V variant's disk `dir` holds, whose binaries are `binaries`.
/// Its contents alone, a disk without its binary, and one whose contents say
/// that it runs another relay or is another build's are refused.
fn hyperv_disk(dir: &Path, binaries: &[Binary]) -> Result<Option<Image>> {
    let file = |role: &str| {
        let name = hyperv_file(role);
        dir.join(&name)
            .exists()
            .then(|| File::read(dir, name))
            .transpose()
    };
    let (disk, contents) = match (file(DISK)?, file(CONTENTS)?) {
        (None, None) => return Ok(None),
        (None, Some(contents)) => {
            return Err(format!(
                "release: {} holds {} but not {}: the Hyper-V disk ships with its contents or alone",
                dir.display(),
                contents.name,
                hyperv_file(DISK)
            ));
        }
        (Some(disk), contents) => (disk, contents),
    };
    let Some(binary) = binaries.iter().find(|b| b.platform.arch == HYPERV_ARCH) else {
        return Err(format!(
            "release: {} holds the hyperv-vm disk for {HYPERV_ARCH} but no relay_linux_{HYPERV_ARCH}: a disk ships with its binary",
            dir.display()
        ));
    };
    if let Some(contents) = &contents
        && !described(dir, contents, binary, "disk", &[("appliance.vhdx", &disk)])?
    {
        return Err(format!(
            "release: {} does not describe the {} beside it: take the two files of one build",
            contents.name, disk.name
        ));
    }
    Ok(Some(Image {
        shape: HYPERV_SHAPE,
        platform: binary.platform,
        files: std::iter::once((DISK, disk))
            .chain(contents.map(|c| (CONTENTS, c)))
            .collect(),
    }))
}

/// Whether `contents`, the `manifest.json` of an `appliance build`, describes
/// `files`, each beside the name the build gave it. One that gives no relay,
/// or another than `binary`, is refused; `what` is the thing it is of.
fn described(
    dir: &Path,
    contents: &File,
    binary: &Binary,
    what: &str,
    files: &[(&str, &File)],
) -> Result<bool> {
    let path = dir.join(&contents.name);
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let files: Vec<_> = files
        .iter()
        .map(|(name, f)| (*name, f.size, &f.sha256[..]))
        .collect();
    let Some((relay, same)) =
        crate::appliance::described(&text, binary.platform.alpine_arch(), &files)
    else {
        return Err(format!(
            "release: {} gives no sbin/relay: it is the manifest.json that `cargo xtask appliance build` wrote beside the {what}",
            contents.name
        ));
    };
    if relay != binary.file.sha256 {
        return Err(format!(
            "release: {} gives sbin/relay sha256 {relay}, and {} is {}: build the {what} from that binary",
            contents.name, binary.file.name, binary.file.sha256
        ));
    }
    Ok(same)
}

/// The manifest (FORM-3). No string in it needs escaping: [`version`] and
/// go.mod's versions hold no quote, backslash or control character. A binary
/// gives no `memory_mib`, which nothing has measured; an image's is the
/// memory it is tested with. With no image there is no `shapes`.
fn manifest(
    version: &str,
    specs: &[String],
    binaries: &[Binary],
    images: &[Image],
    containers: &[Container],
    repository: Option<&str>,
) -> String {
    let list =
        |items: &mut dyn Iterator<Item = String>, sep: &str| items.collect::<Vec<_>>().join(sep);
    let specs = list(&mut specs.iter().map(|s| format!("    \"{s}\"")), ",\n");
    let binaries = list(
        &mut binaries.iter().map(|b| {
            let Platform { os, arch, modes } = b.platform;
            let modes = list(&mut modes.iter().map(|m| format!("\"{m}\"")), ", ");
            format!(
                r#"    {{
      "os": "{os}",
      "arch": "{arch}",
      "modes": [{modes}],
      "file": {{
        "name": "{}",
        "size": {},
        "sha256": "{}"
      }}
    }}"#,
                b.file.name, b.file.size, b.file.sha256
            )
        }),
        ",\n",
    );
    let images = list(
        &mut images.iter().map(|i| {
            let Platform { os, arch, .. } = i.platform;
            let shape = i.shape;
            let files = list(
                &mut i.files.iter().map(|(role, f)| {
                    format!(
                        r#"        "{role}": {{
          "name": "{}",
          "size": {},
          "sha256": "{}"
        }}"#,
                        f.name, f.size, f.sha256
                    )
                }),
                ",\n",
            );
            format!(
                r#"    {{
      "shape": "{shape}",
      "os": "{os}",
      "arch": "{arch}",
      "memory_mib": {MEMORY_MIB},
      "files": {{
{files}
      }}
    }}"#
            )
        }),
        ",\n",
    );
    // The shape's entry names its image by digest only, never a tag
    // (OCIIMAGE-4), and only in the repository it is told of.
    let containers = containers.iter().map(|c| {
        let Platform { os, arch, .. } = c.platform;
        let image = repository.map_or_else(String::new, |r| {
            format!("\n      \"image\": \"{r}@{}\",", c.digest)
        });
        let File { name, size, sha256 } = &c.file;
        format!(
            r#"    {{
      "shape": "{OCI_SHAPE}",
      "os": "{os}",
      "arch": "{arch}",{image}
      "files": {{
        "{ARCHIVE}": {{
          "name": "{name}",
          "size": {size},
          "sha256": "{sha256}"
        }}
      }}
    }}"#
        )
    });
    let entries: Vec<String> = (!images.is_empty())
        .then_some(images)
        .into_iter()
        .chain(containers)
        .collect();
    let shapes = if entries.is_empty() {
        String::new()
    } else {
        format!(",\n  \"shapes\": [\n{}\n  ]", entries.join(",\n"))
    };
    format!(
        r#"{{
  "manifest_version": 1,
  "relay": "buildwarden-relay",
  "version": "{version}",
  "specs": [
{specs}
  ],
  "binaries": [
{binaries}
  ]{shapes}
}}
"#
    )
}

/// Runs each suite of [`RELEASE_SUITES`] on the release at `source`, a
/// directory or, for a published one, its https base location. On Linux they
/// start the host's binary on this host's loopback with this command's
/// privileges, which needs none, boot the host's image in the harness's
/// sandbox, which needs root and qemu, and start the host's container image
/// there, which needs root and docker; elsewhere they report those cases not
/// applicable, as they do a shape's that the release does not carry.
pub fn check(root: &Path, source: &str) -> Result {
    let source = if source.starts_with("https://") {
        source.to_owned()
    } else {
        std::fs::canonicalize(source)
            .map_err(|e| format!("cannot read the release {source}: {e}"))?
            .display()
            .to_string()
    };
    let text = target(&source)?;
    let suites = RELEASE_SUITES
        .iter()
        .map(|suite| build_suite(root, suite))
        .collect::<Result<Vec<_>>>()?;
    let file = root.join("target/conformance/release.toml");
    std::fs::write(&file, text).map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    // The harness takes KVM or emulation as `appliance check` does, and tells
    // only of a boot that fails.
    if cfg!(target_os = "linux") {
        println!(
            "release: an image for this host's architecture boots by {}",
            crate::appliance::check::accelerator().1
        );
    }
    let mut failed = Vec::new();
    for (name, suite) in RELEASE_SUITES.iter().zip(&suites) {
        let run = Cmd::new(&suite.display().to_string(), root)
            .args(["run", "-target"])
            .args([file.as_os_str()])
            .run();
        if let Err(e) = run {
            failed.push(format!("{e}: the release {source} does not pass {name}"));
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed.join("\n"))
    }
}

/// The harness's target file for a release: its source, as a TOML literal
/// string, which has no escapes.
fn target(source: &str) -> Result<String> {
    if source.contains('\'') || source.chars().any(char::is_control) {
        return Err(format!(
            "the release {source:?} holds a quote or a control character: move it"
        ));
    }
    Ok(format!(
        "role = \"release\"\n\n[release]\nsource = '{source}'\n"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn a_tags_form_gives_its_version_and_branch() {
        for (tag, version, branch) in [
            ("v1.0.0-dev.1", "1.0.0-dev.1", PROGRAM),
            ("v1.20.3-rc.10", "1.20.3-rc.10", PROGRAM),
            ("v1.0.0", "1.0.0", MAIN),
            ("v10.0.0", "10.0.0", MAIN),
        ] {
            assert_eq!(parse_tag(tag), Ok((version, branch)), "{tag}");
        }
        // The forms are as before, and a v0 version is refused for the
        // package's tags of the Go relay, which an image would take.
        for tag in ["v0.1.0-dev.4", "v0.7.0", "v0.0.1"] {
            let err = parse_tag(tag).unwrap_err();
            assert!(
                err.contains("start at v1.0.0, and the v0 tags of ghcr.io/buildwarden/relay are the Go relay's"),
                "{tag}: {err}"
            );
        }
        for tag in [
            "0.1.0",
            "v0.1",
            "v0.1.0.0",
            "v0.01.0",
            "v0.1.x",
            "v0.1.0-",
            "v0.1.0-dev",
            "v0.1.0-dev.0",
            "v0.1.0-dev.01",
            "v0.1.0-dev.1.2",
            "v0.1.0-beta.1",
            "v0.1.0+build",
            "v",
            "vm-image",
        ] {
            let err = parse_tag(tag).unwrap_err();
            assert!(err.contains("makes no release"), "{tag}: {err}");
        }
    }

    #[test]
    fn a_version_needs_no_quoting() {
        for ok in ["dev", "0.1.0-dev.2", "0.4.0+internal.2"] {
            assert_eq!(check_version(ok.into()), Ok(ok.into()));
        }
        // An empty RELAY_VERSION, a workflow's unset expression, is refused:
        // the start line would give no version at all.
        for bad in ["", "0.1 0", "0.1\"", "0.1\\", "0.1\n", &"1".repeat(256)] {
            assert!(check_version(bad.into()).is_err(), "{bad:?}");
        }
    }

    const RELEASED: &str = "module m

tool github.com/buildwarden/buildwarden-specs/relay-claim/cmd/bw-conformance-relay-claim

require (
	github.com/buildwarden/buildwarden-specs/conformance v0.3.0-dev.3 // indirect
	github.com/buildwarden/buildwarden-specs/relay-claim v0.2.0-dev.2 // indirect
	golang.org/x/exp v0.0.0-20250711185948-6ae5c78190dc // indirect
)
";

    // A pin at a commit is written as it stands, for the dry run between
    // specification tags, and is what a tag is refused for: whether it is
    // the specification's own or only the harness's.
    #[test]
    fn a_pin_at_a_commit_is_written_and_reported() {
        assert_eq!(
            pin("relay-claim", RELEASED),
            Ok(Pin {
                spec: "relay-claim/v0.2.0-dev.2".into(),
                interim: None
            })
        );
        let commit = "v0.2.0-dev.1.0.20261221220154-a97e5c2c083e";
        let own = RELEASED.replace("v0.2.0-dev.2", commit);
        assert_eq!(
            pin("relay-claim", &own),
            Ok(Pin {
                spec: format!("relay-claim/{commit}"),
                interim: Some(
                    "conformance/relay-claim/go.mod names relay-claim at commit a97e5c2c083e"
                        .into()
                )
            })
        );
        let harness = format!(
            "{RELEASED}\nreplace {SPECS}/conformance v0.3.0-dev.3 => {SPECS}/conformance {commit}\n"
        );
        assert_eq!(
            pin("relay-claim", &harness),
            Ok(Pin {
                spec: "relay-claim/v0.2.0-dev.2".into(),
                interim: Some(
                    "conformance/relay-claim/go.mod names conformance at commit a97e5c2c083e"
                        .into()
                )
            })
        );
        assert!(pin("relay-guest-api", RELEASED).is_err());
    }

    /// A directory of fixture files, removed when dropped.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str, files: &[(&str, &str)]) -> Self {
            let dir =
                std::env::temp_dir().join(format!("xtask-release-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            for (file, content) in files {
                let file = dir.join(file);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, content).unwrap();
            }
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The fixture's one pin module of a suite, and its pins of the ledger's
    /// format.
    const PIN: &str = "conformance/relay-claim/go.mod";
    const LEDGER_PINS: &str = "conformance/ledger/go.mod";

    /// The ledger format's pins, all at `version`.
    fn ledger_pins(version: &str) -> String {
        LEDGER_SPECS
            .map(|name| format!("require {SPECS}/{name} {version}\n"))
            .concat()
    }

    /// A git repository as the workflow checks one out: `origin/main` and
    /// `origin/program/componentization` each have a commit the other has
    /// not, and each tag of `tags` is on the tip of the branch beside it.
    /// Its tree holds one suite's pin module and the ledger format's, at
    /// releases.
    fn tagged(name: &str, tags: &[(&str, &str)]) -> Dir {
        let ledger = ledger_pins("v0.1.0-dev.1");
        let dir = Dir::new(name, &[(PIN, RELEASED), (LEDGER_PINS, &ledger)]);
        // --git-dir, so that a GIT_DIR a git hook has set never sends the
        // fixture's refs and tags to the repository under test. Plumbing,
        // so that the machine's git configuration (signing, hooks) is not
        // used.
        let git = |args: &[&str]| {
            Cmd::new("git", &dir.0)
                .args(["--git-dir=.git", "-c", "user.name=xtask"])
                .args(["-c", "user.email=xtask@invalid"])
                .args(args)
                .read()
                .unwrap()
                .trim()
                .to_owned()
        };
        git(&["init", "--quiet"]);
        // Of an empty standard input: the empty tree.
        let tree = git(&["mktree"]);
        let base = git(&["commit-tree", &tree, "-m", "base"]);
        for branch in [MAIN, PROGRAM] {
            let tip = git(&["commit-tree", &tree, "-p", &base, "-m", branch]);
            git(&["update-ref", &format!("refs/remotes/origin/{branch}"), &tip]);
            for (tag, _) in tags.iter().filter(|(_, on)| *on == branch) {
                git(&["update-ref", &format!("refs/tags/{tag}"), &tip]);
            }
        }
        dir
    }

    // The next three hold check_tag itself, at v1 versions since a v0 one is
    // refused by its form now: their intent, a tag's branch and pins, is the
    // same at any version that makes a release, which only a real tag runs: the
    // dry run skips it, so without them the first sign of a refusal lost
    // would be a release published that should not be.
    #[test]
    fn a_tag_on_its_branch_with_released_pins_is_accepted() {
        let repo = tagged("accepted", &[("v1.0.0-dev.2", PROGRAM), ("v1.0.0", MAIN)]);
        assert_eq!(check_tag(&repo.0, "v1.0.0-dev.2"), Ok(()));
        assert_eq!(check_tag(&repo.0, "v1.0.0"), Ok(()));
    }

    #[test]
    fn a_tag_of_another_form_or_off_its_branch_is_refused() {
        let repo = tagged(
            "refused",
            &[
                // Each on a branch that makes releases: only its form is
                // wrong.
                ("v1.0.0-beta.1", PROGRAM),
                ("v1.0", MAIN),
                ("v1.0.0-dev.2", MAIN),
                ("v1.0.0-rc.1", MAIN),
                ("v1.0.0", PROGRAM),
            ],
        );
        for (tag, why) in [
            ("v1.0.0-beta.1", "makes no release"),
            ("v1.0", "makes no release"),
            ("v1.0.0-dev.2", "is not on program/componentization"),
            ("v1.0.0-rc.1", "is not on program/componentization"),
            ("v1.0.0", "is not on main"),
            // No such tag: git cannot answer, which is not a yes.
            ("v1.1.0", "cannot tell whether"),
        ] {
            let err = check_tag(&repo.0, tag).expect_err(tag);
            assert!(err.contains(why), "{tag}: {err}");
        }
    }

    #[test]
    fn a_tag_whose_tree_pins_a_commit_is_refused() {
        let repo = tagged("interim", &[("v1.0.0-dev.2", PROGRAM), ("v1.0.0", MAIN)]);
        let commit = "v0.2.0-dev.1.0.20261221220154-a97e5c2c083e";
        let interim = RELEASED.replace("v0.2.0-dev.2", commit);
        std::fs::write(repo.0.join(PIN), interim).unwrap();
        for tag in ["v1.0.0-dev.2", "v1.0.0"] {
            let err = check_tag(&repo.0, tag).expect_err(tag);
            assert!(
                err.contains("names relay-claim at commit a97e5c2c083e"),
                "{tag}: {err}"
            );
        }
    }

    // Between the ledger format's merge and its tags its pins name a commit:
    // no release may be made of that, and the refusal names each directory.
    #[test]
    fn a_tag_whose_tree_pins_the_ledger_s_format_at_a_commit_is_refused() {
        let repo = tagged("ledger", &[("v1.0.0-dev.2", PROGRAM)]);
        let interim = ledger_pins("v0.0.0-20261221220154-a97e5c2c083e");
        std::fs::write(repo.0.join(LEDGER_PINS), interim).unwrap();
        let err = check_tag(&repo.0, "v1.0.0-dev.2").unwrap_err();
        for name in LEDGER_SPECS {
            let want = format!("ledger/go.mod names {name} at commit a97e5c2c083e");
            assert!(err.contains(&want), "{want}: {err}");
        }
    }

    // Windows has neither sha256sum nor shasum, and makes no release.
    #[cfg(unix)]
    #[test]
    fn the_manifest_is_the_binaries_and_the_pins() {
        let dir = Dir::new(
            "manifest",
            &[
                ("relay_linux_arm64", "arm"),
                ("relay_linux_amd64", "linux"),
                // An earlier manifest is replaced, not refused.
                (MANIFEST, "stale"),
            ],
        );
        let binaries = binaries(&dir.0).unwrap();
        let specs = [
            "bootstrap-config/v0.2.0".into(),
            "relay-claim/v0.2.0".into(),
        ];
        assert_eq!(
            manifest("0.1.0-dev.2", &specs, &binaries, &[], &[], None),
            r#"{
  "manifest_version": 1,
  "relay": "buildwarden-relay",
  "version": "0.1.0-dev.2",
  "specs": [
    "bootstrap-config/v0.2.0",
    "relay-claim/v0.2.0"
  ],
  "binaries": [
    {
      "os": "linux",
      "arch": "amd64",
      "modes": ["container", "vm"],
      "file": {
        "name": "relay_linux_amd64",
        "size": 5,
        "sha256": "caf90169eefa5f807d577486b9f795ab86ae2983c5c20806cff959117e90af18"
      }
    },
    {
      "os": "linux",
      "arch": "arm64",
      "modes": ["container", "vm"],
      "file": {
        "name": "relay_linux_arm64",
        "size": 3,
        "sha256": "ddf7ff5ebd9d66ce161466c1c0262430fa04de32b0e420ee3f489e2e2112e386"
      }
    }
  ]
}
"#
        );
    }

    // What a shape is made of, and the relay's sum, which its contents give:
    // the manifest.json of a build, as far as a release reads it.
    #[cfg(unix)]
    fn contents(arch: &str, relay: &str) -> String {
        format!(
            r#"{{
  "arch": "{arch}",
  "kernel": {{
    "file": "vmlinuz",
    "size": 6,
    "sha256": "{KERNEL_SUM}"
  }},
  "initramfs": {{
    "file": "initramfs",
    "size": 4,
    "sha256": "{ROOT_SUM}",
    "files": [
      {{ "path": "init", "size": 1, "sha256": "00",
        "origin": "x" }},
      {{ "path": "sbin/relay", "size": 5, "sha256": "{relay}",
        "origin": "x" }}
"#
        )
    }
    // The sums of "kernel", "root" and "linux".
    #[cfg(unix)]
    const KERNEL_SUM: &str = "6923dd1bc0460082c5d55a831908c24a282860b7f1cd6c2b79cf1bc8857c639c";
    #[cfg(unix)]
    const ROOT_SUM: &str = "4813494d137e1631bba301d5acab6e7bb7aa74ce1185d456565ef51d737677b2";
    #[cfg(unix)]
    const RELAY_SUM: &str = "caf90169eefa5f807d577486b9f795ab86ae2983c5c20806cff959117e90af18";

    #[cfg(unix)]
    fn release_of(name: &str, files: &[(&str, &str)]) -> Result<String> {
        release_with(name, files, &[], None)
    }

    /// The manifest of a directory of `files` and of the binary files
    /// `raw`, with `-image` `repository`.
    #[cfg(unix)]
    fn release_with(
        name: &str,
        files: &[(&str, &str)],
        raw: &[(&str, &[u8])],
        repository: Option<&str>,
    ) -> Result<String> {
        let dir = Dir::new(name, files);
        for (file, content) in raw {
            std::fs::write(dir.0.join(file), content).unwrap();
        }
        let binaries = binaries(&dir.0)?;
        let mut images = images(&dir.0, &binaries)?;
        images.extend(hyperv_disk(&dir.0, &binaries)?);
        let containers = containers(&dir.0, &binaries)?;
        Ok(manifest(
            "0.1.0-dev.2",
            &[],
            &binaries,
            &images,
            &containers,
            repository,
        ))
    }

    #[cfg(unix)]
    #[test]
    fn an_image_is_a_shape_beside_its_binary() {
        let contents = contents("x86_64", RELAY_SUM);
        let text = release_of(
            "image",
            &[
                ("relay_linux_amd64", "linux"),
                ("relay_linux_arm64", "arm"),
                ("linux-vm_amd64_kernel", "kernel"),
                ("linux-vm_amd64_initramfs", "root"),
                ("linux-vm_amd64_contents.json", &contents),
                // An operator's may leave the contents out.
                ("linux-vm_arm64_kernel", "kernel"),
                ("linux-vm_arm64_initramfs", "root"),
            ],
        )
        .unwrap();
        let (_, shapes) = text.split_once("\n  ],\n  \"shapes\": ").unwrap();
        let sum = {
            let dir = Dir::new("image-contents", &[("c", &contents)]);
            crate::appliance::sha256(&dir.0.join("c")).unwrap()
        };
        assert_eq!(
            shapes,
            format!(
                r#"[
    {{
      "shape": "linux-vm/v1",
      "os": "linux",
      "arch": "amd64",
      "memory_mib": 512,
      "files": {{
        "kernel": {{
          "name": "linux-vm_amd64_kernel",
          "size": 6,
          "sha256": "{KERNEL_SUM}"
        }},
        "initramfs": {{
          "name": "linux-vm_amd64_initramfs",
          "size": 4,
          "sha256": "{ROOT_SUM}"
        }},
        "contents": {{
          "name": "linux-vm_amd64_contents.json",
          "size": {},
          "sha256": "{sum}"
        }}
      }}
    }},
    {{
      "shape": "linux-vm/v1",
      "os": "linux",
      "arch": "arm64",
      "memory_mib": 512,
      "files": {{
        "kernel": {{
          "name": "linux-vm_arm64_kernel",
          "size": 6,
          "sha256": "{KERNEL_SUM}"
        }},
        "initramfs": {{
          "name": "linux-vm_arm64_initramfs",
          "size": 4,
          "sha256": "{ROOT_SUM}"
        }}
      }}
    }}
  ]
}}
"#,
                contents.len()
            )
        );
    }

    #[cfg(unix)]
    fn named(text: &str) -> (&str, &str) {
        ("linux-vm_amd64_contents.json", text)
    }

    #[cfg(unix)]
    #[test]
    fn an_image_that_is_not_whole_or_not_its_binary_s_is_refused() {
        let binary = ("relay_linux_amd64", "linux");
        let kernel = ("linux-vm_amd64_kernel", "kernel");
        let initramfs = ("linux-vm_amd64_initramfs", "root");
        let good = contents("x86_64", RELAY_SUM);
        let other_relay = contents("x86_64", ROOT_SUM);
        let other_arch = contents("aarch64", RELAY_SUM);
        let other_relay_why = format!(
            "release: linux-vm_amd64_contents.json gives sbin/relay sha256 {ROOT_SUM}, and relay_linux_amd64 is {RELAY_SUM}: build the image from that binary"
        );
        for (files, why) in [
            (
                &[binary, kernel][..],
                "holds linux-vm_amd64_kernel but not linux-vm_amd64_initramfs: an image has a kernel and an initramfs",
            ),
            (
                &[binary, initramfs],
                "holds linux-vm_amd64_initramfs but not linux-vm_amd64_kernel: an image has",
            ),
            (
                &[binary, named(&good)],
                "holds linux-vm_amd64_contents.json but not linux-vm_amd64_kernel: an image has",
            ),
            (
                &[("relay_linux_arm64", "arm"), kernel, initramfs],
                "holds the linux-vm image for amd64 but no relay_linux_amd64: an image ships with its binary",
            ),
            (
                &[binary, kernel, initramfs, named(&other_relay)],
                &other_relay_why,
            ),
            (
                &[binary, kernel, initramfs, named(&other_arch)],
                "take the three files of one build",
            ),
            // The same length, so that the sum alone tells.
            (
                &[
                    binary,
                    ("linux-vm_amd64_kernel", "kernal"),
                    initramfs,
                    named(&good),
                ],
                "take the three files of one build",
            ),
            (
                &[binary, kernel, initramfs, named("{}")],
                "gives no sbin/relay",
            ),
            (
                &[binary, kernel, initramfs, ("linux-vm_amd64_disk", "x")],
                "linux-vm_amd64_disk is no file of a release",
            ),
            (
                &[binary, ("linux-vm_riscv64_kernel", "x")],
                "linux-vm_riscv64_kernel is no file of a release",
            ),
        ] {
            let err = release_of("bad-image", files).unwrap_err();
            assert!(err.contains(why), "{err}\nnot\n{why}");
        }
    }

    // A container image is an entry of its own, after the linux-vm ones,
    // and names its image in a registry only when -image says which.
    #[cfg(unix)]
    #[test]
    fn a_container_image_is_a_shape_beside_its_binary() {
        let (archive, digest) = crate::oci::tests::layout("linux", "amd64", 1);
        let size = archive.len();
        let sum = {
            let dir = Dir::new("oci-sum", &[]);
            std::fs::write(dir.0.join("a"), &archive).unwrap();
            crate::appliance::sha256(&dir.0.join("a")).unwrap()
        };
        let files = [("relay_linux_amd64", "linux")];
        let raw: [(&str, &[u8]); 1] = [("oci-image_amd64.tar", &archive)];
        for repository in [None, Some("ghcr.io/buildwarden/relay")] {
            let text = release_with("oci", &files, &raw, repository).unwrap();
            let (_, shapes) = text.split_once("\n  ],\n  \"shapes\": ").unwrap();
            let image = repository.map_or_else(String::new, |r| {
                format!("\n      \"image\": \"{r}@{digest}\",")
            });
            assert_eq!(
                shapes,
                format!(
                    r#"[
    {{
      "shape": "oci-image/v1",
      "os": "linux",
      "arch": "amd64",{image}
      "files": {{
        "archive": {{
          "name": "oci-image_amd64.tar",
          "size": {size},
          "sha256": "{sum}"
        }}
      }}
    }}
  ]
}}
"#
                )
            );
        }
        // Beside an appliance it comes after its entries.
        let contents = contents("x86_64", RELAY_SUM);
        let both = release_with(
            "oci-and-vm",
            &[
                ("relay_linux_amd64", "linux"),
                ("linux-vm_amd64_kernel", "kernel"),
                ("linux-vm_amd64_initramfs", "root"),
                ("linux-vm_amd64_contents.json", &contents),
            ],
            &raw,
            None,
        )
        .unwrap();
        let vm = both.find("\"linux-vm/v1\"").unwrap();
        let oci = both.find("\"oci-image/v1\"").unwrap();
        assert!(vm < oci, "{both}");
        assert!(
            both.contains("}\n    },\n    {\n      \"shape\": \"oci-image/v1\""),
            "{both}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_container_image_without_its_binary_or_of_another_kind_is_refused() {
        let (amd64, _) = crate::oci::tests::layout("linux", "amd64", 1);
        let (two, _) = crate::oci::tests::layout("linux", "amd64", 2);
        let (arm64, _) = crate::oci::tests::layout("linux", "arm64", 1);
        let binary = ("relay_linux_amd64", "linux");
        for (files, archive, why) in [
            (
                &[("relay_linux_arm64", "arm")][..],
                &amd64,
                "holds oci-image_amd64.tar but no relay_linux_amd64: an image ships with its binary",
            ),
            (
                &[binary],
                &two,
                "oci-image_amd64.tar is not an OCI image layout of one image for linux/amd64: its index.json names 2 descriptors, not one",
            ),
            (
                &[binary],
                &arm64,
                "is not an OCI image layout of one image for linux/amd64: its image is for linux/arm64",
            ),
        ] {
            let raw: [(&str, &[u8]); 1] = [("oci-image_amd64.tar", archive)];
            let err = release_with("bad-oci", files, &raw, None).unwrap_err();
            assert!(err.contains(why), "{err}\nnot\n{why}");
        }
    }

    #[test]
    fn image_is_a_repository_with_no_tag_and_no_digest() {
        for ok in [
            "ghcr.io/buildwarden/relay",
            "registry.example:5000/team/relay-image",
            "localhost:5000/r",
        ] {
            assert_eq!(check_repository(ok), Ok(()), "{ok}");
        }
        for bad in [
            "relay",
            "ghcr.io/buildwarden/relay:v1.0.0",
            "ghcr.io/buildwarden/relay@sha256:00",
            "ghcr.io/Buildwarden/relay",
            "ghcr.io//relay",
            "ghcr.io/relay/",
            "",
        ] {
            let err = check_repository(bad).unwrap_err();
            assert!(
                err.contains("is not a repository: give it as <registry>/<path>"),
                "{bad}: {err}"
            );
        }
    }

    // The workflow always gives -image; an operator who gives it with no
    // image to name is told so, rather than given a manifest without one.
    #[cfg(unix)]
    #[test]
    fn image_without_a_container_image_is_refused() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let dir = Dir::new("image-no-oci", &[("relay_linux_amd64", "linux")]);
        let err = write_manifest(&root, &dir.0, Some("ghcr.io/buildwarden/relay")).unwrap_err();
        assert!(
            err.contains("-image is given and") && err.contains("holds no oci-image_<arch>.tar"),
            "{err}"
        );
        assert!(!dir.0.join(MANIFEST).exists());
    }

    /// The Hyper-V variant's `manifest.json` as far as a release reads it: the
    /// common one's keys, and its disk, whose bytes the fixtures give as the
    /// "root" of [`ROOT_SUM`].
    #[cfg(unix)]
    fn hyperv_contents(relay: &str) -> String {
        let common = contents("x86_64", relay);
        format!(
            r#"{common}  "disk": {{
    "file": "appliance.vhdx",
    "size": 4,
    "sha256": "{ROOT_SUM}",
    "format": "vhdx-fixed"
"#
        )
    }

    // Its entry follows the images', and an operator's may have no contents
    // and stand beside no linux-vm image.
    #[cfg(unix)]
    #[test]
    fn the_hyper_v_disk_is_a_shape_beside_its_binary() {
        let binary = ("relay_linux_amd64", "linux");
        let disk = ("hyperv-vm_amd64_disk.vhdx", "root");
        let contents = hyperv_contents(RELAY_SUM);
        let sum = {
            let dir = Dir::new("hyperv-contents", &[("c", &contents)]);
            crate::appliance::sha256(&dir.0.join("c")).unwrap()
        };
        let described = ("hyperv-vm_amd64_contents.json", &contents[..]);
        let text = release_of(
            "hyperv",
            &[
                binary,
                ("linux-vm_amd64_kernel", "kernel"),
                ("linux-vm_amd64_initramfs", "root"),
                disk,
                described,
            ],
        )
        .unwrap();
        let head = r#"    {
      "shape": "hyperv-vm/v1",
      "os": "linux",
      "arch": "amd64",
      "memory_mib": 512,
      "files": {
"#;
        let file = format!(
            r#"        "disk": {{
          "name": "hyperv-vm_amd64_disk.vhdx",
          "size": 4,
          "sha256": "{ROOT_SUM}"
        }}"#
        );
        let end = "\n      }\n    }\n  ]\n}\n";
        let want = format!(
            r#"    }},
{head}{file},
        "contents": {{
          "name": "hyperv-vm_amd64_contents.json",
          "size": {},
          "sha256": "{sum}"
        }}{end}"#,
            contents.len()
        );
        assert!(text.contains(r#""shape": "linux-vm/v1""#), "{text}");
        assert!(text.ends_with(&want), "{text}\ndoes not end\n{want}");

        let alone = release_of("hyperv-alone", &[binary, disk]).unwrap();
        let want = format!("  \"shapes\": [\n{head}{file}{end}");
        assert!(alone.ends_with(&want), "{alone}\ndoes not end\n{want}");
    }

    #[cfg(unix)]
    fn hyperv_named(text: &str) -> (&str, &str) {
        ("hyperv-vm_amd64_contents.json", text)
    }

    // The disk in a release is one build's, and runs the relay beside it: the
    // one the suites tested.
    #[cfg(unix)]
    #[test]
    fn a_hyper_v_disk_that_is_not_whole_or_not_its_binary_s_is_refused() {
        let binary = ("relay_linux_amd64", "linux");
        let disk = ("hyperv-vm_amd64_disk.vhdx", "root");
        let good = hyperv_contents(RELAY_SUM);
        let other_relay = hyperv_contents(ROOT_SUM);
        // A linux-vm image's own contents, which describe no disk.
        let of_the_image = contents("x86_64", RELAY_SUM);
        let other_relay_why = format!(
            "release: hyperv-vm_amd64_contents.json gives sbin/relay sha256 {ROOT_SUM}, and relay_linux_amd64 is {RELAY_SUM}: build the disk from that binary"
        );
        let other_disk = "release: hyperv-vm_amd64_contents.json does not describe the hyperv-vm_amd64_disk.vhdx beside it: take the two files of one build";
        for (files, why) in [
            (
                &[binary, hyperv_named(&good)][..],
                "holds hyperv-vm_amd64_contents.json but not hyperv-vm_amd64_disk.vhdx: the Hyper-V disk ships with its contents or alone",
            ),
            (
                &[("relay_linux_arm64", "arm"), disk],
                "holds the hyperv-vm disk for amd64 but no relay_linux_amd64: a disk ships with its binary",
            ),
            (
                &[binary, disk, hyperv_named(&other_relay)],
                &other_relay_why,
            ),
            // The same length, so that the sum alone tells.
            (
                &[
                    binary,
                    ("hyperv-vm_amd64_disk.vhdx", "boot"),
                    hyperv_named(&good),
                ],
                other_disk,
            ),
            (&[binary, disk, hyperv_named(&of_the_image)], other_disk),
            (&[binary, disk, hyperv_named("{}")], "gives no sbin/relay"),
            (
                &[binary, ("hyperv-vm_arm64_disk.vhdx", "x")],
                "hyperv-vm_arm64_disk.vhdx is no file of a release",
            ),
            // The refusal lists every file a release may hold, the
            // Hyper-V disk's two among them; the container image's archive,
            // which the list ends with since oci-image/v1, does not change
            // that it names them.
            (
                &[binary, ("hyperv-vm_amd64_disk", "x")],
                "linux-vm_<arch>_contents.json, hyperv-vm_amd64_disk.vhdx, hyperv-vm_amd64_contents.json and oci-image_<arch>.tar",
            ),
        ] {
            let err = release_of("bad-hyperv", files).unwrap_err();
            assert!(err.contains(why), "{err}\nnot\n{why}");
        }
    }

    #[test]
    fn a_directory_that_is_no_release_is_refused() {
        let empty = Dir::new("empty", &[(MANIFEST, "{}")]);
        let err = binaries(&empty.0).err().unwrap();
        assert!(err.contains("holds no binary"), "{err}");
        // A Mac's binary, which releases before this one had, is as stray as
        // Windows's: the relay is for Linux only.
        for file in ["relay_windows_amd64.exe", "relay_darwin_arm64"] {
            let stray = Dir::new("stray", &[("relay_linux_amd64", "linux"), (file, "MZ")]);
            let err = binaries(&stray.0).err().unwrap();
            assert!(
                err.contains(&format!("{file} is no file of a release")),
                "{err}"
            );
        }
    }

    // This repository's own pins, the manifest's `specs`: all nine
    // specifications of a relay, of its release and of the shapes in it, and
    // the ten directories of the ledger format it writes.
    #[test]
    fn this_repository_s_pins_are_the_specs() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let pins = pins(&root).unwrap();
        let specs: Vec<&str> = pins
            .iter()
            .filter_map(|p| p.spec.split('/').next())
            .collect();
        assert_eq!(
            specs,
            [
                "bootstrap-config",
                "build-ledger",
                "collector-inputs",
                "collector-outputs",
                "environment-oci-image",
                "environment-vm-disk-chain",
                "metadata-artifact",
                "metadata-environment",
                "metadata-environment-container",
                "metadata-http-body",
                "metadata-http-headers",
                "metadata-http-open",
                "metadata-redacted",
                "relay-claim",
                "relay-guest-api",
                "relay-release-forms",
                "relay-shape-hyperv-vm",
                "relay-shape-linux-vm",
                "relay-shape-oci-image"
            ]
        );
    }

    // What the publish job checks and uploads, and the notes tell a user to
    // check, is every file of the manifest, the images' as the binaries',
    // and a manifest with no image is taken too. Linux alone: the workflow's
    // runners have jq, as a Linux contributor's gate then needs.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_publish_job_takes_every_file_of_the_manifest() {
        const FILTER: &str = r#"(.binaries[].file, .shapes[]?.files[]) | "\(.sha256)  \(.name)""#;
        let workflow = include_str!("../../.github/workflows/release.yml");
        assert!(workflow.contains(&format!(
            "jq -r '{FILTER}' relay-release.json > ../SHA256SUMS"
        )));
        // The notes' command, in the words of a shell's double quotes.
        let shown = FILTER.replace('\\', "\\\\").replace('"', "\\\"");
        assert!(workflow.contains(&format!("jq -r '{shown}' relay-release.json | sha256sum")));

        let binary = ("relay_linux_amd64", "linux");
        let contents = contents("x86_64", RELAY_SUM);
        let image = [
            binary,
            ("linux-vm_amd64_kernel", "kernel"),
            ("linux-vm_amd64_initramfs", "root"),
            named(&contents),
            ("hyperv-vm_amd64_disk.vhdx", "root"),
        ];
        for files in [&image[..], &[binary]] {
            let text = release_of("publish-manifest", files).unwrap();
            let dir = Dir::new("publish", &[(MANIFEST, &text)]);
            let sums = Cmd::new("jq", &dir.0)
                .args(["-r", FILTER, MANIFEST])
                .read()
                .unwrap();
            let names: Vec<&str> = sums.lines().filter_map(|l| l.get(66..)).collect();
            let want: Vec<&str> = files.iter().map(|(name, _)| *name).collect();
            assert_eq!(names, want);
        }
    }

    // The publish job runs on a tag alone, so no dry run shows a step of it
    // that looks for another step's file in the wrong directory, or whose
    // pipeline fails unseen: one directory and one shell, bash with pipefail,
    // are set for every step, no step sets its own, and none reads a file in
    // a process substitution, whose failure pipefail does not see.
    #[test]
    fn the_publish_jobs_steps_share_one_directory_and_pipefail() {
        let workflow =
            // A Windows checkout may have CRLF.
            include_str!("../../.github/workflows/release.yml").replace("\r\n", "\n");
        let (_, publish) = workflow.split_once("\n  publish:\n").unwrap();
        let (job, steps) = publish.split_once("\n    steps:\n").unwrap();
        assert!(job.ends_with(
            "\n    defaults:\n      run:\n        shell: bash\n        working-directory: release"
        ));
        for line in steps.lines().filter(|l| !l.trim().starts_with('#')) {
            for own in ["working-directory:", "shell:", "< <("] {
                assert!(!line.contains(own), "{line}");
            }
        }
    }

    #[test]
    fn a_target_file_names_the_source() {
        assert_eq!(
            target("/tmp/release").unwrap(),
            "role = \"release\"\n\n[release]\nsource = '/tmp/release'\n"
        );
        assert!(target("/tmp/it's").is_err());
    }
}
