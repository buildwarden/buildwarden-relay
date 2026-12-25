//! Where the source of what a release takes from Alpine is, and what is said
//! of it. The kernel is under the GNU General Public License, version 2, and
//! the Hyper-V variant's stub, of systemd, under the GNU Lesser General
//! Public License, version 2.1 or later; a release that carries one links its
//! source and offers it in writing (docs/running.md, "The appliance" and "The
//! Hyper-V variant"). Each text is one file of appliance/ alone
//! ([`Recipe::offer`]), which the image's manifest.json holds with its values
//! filled in and the release's notes take from there.
//!
//! The source is Alpine's recipe and the upstream files the recipe names: the
//! kernel's at the tag of the pinned release, whose netboot tarball holds it,
//! and the stub's at the commit its package's own metadata names, since Alpine
//! may build that package again between two releases. pins.toml holds those files' URLs and
//! sha256s beside the pin of what is built from them, since the recipe gives
//! sha512s alone. `appliance build` fetches none of them.

use std::fmt::Write as _;
use std::path::Path;

use super::{Arch, Download, branch, digest_file, point_release};
use crate::Result;
use crate::cmd::Cmd;

/// Where kernel.org has the kernel's releases, by major version, and where
/// GitHub has systemd's, each by its tag.
pub const KERNEL_ORG: &str = "https://cdn.kernel.org/pub/linux/kernel";
pub const SYSTEMD: &str = "https://github.com/systemd/systemd/archive/refs/tags";

/// Alpine's own mirror of its recipes on GitHub, which serves a file of a
/// tag or a commit by URL alone.
const APORTS: &str = "alpinelinux/aports";

/// One of Alpine's recipes, and what is said of its source.
struct Recipe {
    /// Its directory in Alpine's tree.
    path: &'static str,
    /// The file of the offer of its source.
    offer: &'static str,
    /// The upstream files of one `pkgver`, `None` when it is no version this
    /// knows the files of.
    urls: fn(&str) -> Option<Vec<String>>,
    /// The recipe's own words for those files, and for pages it names.
    known: &'static [&'static str],
    /// The name the recipe saves one of those files as, whose sha512 it
    /// gives, from the last part of its URL and the `pkgver`.
    saved: fn(&str, &str) -> String,
}

/// The recipe that builds linux-virt.
const KERNEL: Recipe = Recipe {
    path: "main/linux-lts",
    offer: "appliance/source-offer.txt",
    urls,
    known: &[
        "https://cdn.kernel.org/pub/linux/kernel/v${pkgver%%.*}.x/linux-$_kernver.tar.xz",
        "https://cdn.kernel.org/pub/linux/kernel/v${pkgver%%.*}.x/patch-$pkgver.xz",
        "https://www.kernel.org",
    ],
    // The recipe saves the patch as patch-X.Y.Z.patch.xz.
    saved: |name, _| {
        if name.starts_with("patch-") {
            name.replace(".xz", ".patch.xz")
        } else {
            name.to_string()
        }
    },
};

/// The recipe that builds the stub, whose package's origin it is.
const STUB: Recipe = Recipe {
    path: "main/systemd-boot",
    offer: "appliance/stub-source-offer.txt",
    urls: stub_urls,
    known: &[
        "https://github.com/systemd/systemd/archive/refs/tags/v$pkgver.tar.gz",
        "https://systemd.io/",
        // The distribution's page, which the build writes into the stub.
        "https://alpinelinux.org/",
    ],
    saved: |_, pkgver| format!("systemd-{pkgver}.tar.gz"),
};

/// The upstream files of the kernel `linux`, `X.Y.Z`: the tarball of `X.Y`,
/// and the patch to `X.Y.Z`, which `X.Y.0` has not. `None` when `linux` is
/// no such version.
pub fn urls(linux: &str) -> Option<Vec<String>> {
    let (x, y, z) = point_release(linux)?;
    let mut urls = vec![format!("{KERNEL_ORG}/v{x}.x/linux-{x}.{y}.tar.xz")];
    if z != 0 {
        urls.push(format!("{KERNEL_ORG}/v{x}.x/patch-{linux}.xz"));
    }
    Some(urls)
}

/// The upstream files of the stub of systemd `pkgver`: its tarball. `None`
/// when `pkgver` is not a release's number, as `262` or `262.2`.
fn stub_urls(pkgver: &str) -> Option<Vec<String>> {
    let number = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    pkgver
        .split('.')
        .all(number)
        .then(|| vec![format!("{SYSTEMD}/v{pkgver}.tar.gz")])
}

/// The upstream files of the stub's package at `version`, `<pkgver>-r<n>`.
pub fn stub_version_urls(version: &str) -> Option<Vec<String>> {
    stub_urls(version.split_once("-r")?.0)
}

/// Refuses a source pin that is not the source of the kernel built in:
/// `kernel` is the version its modules' directory has in the pinned netboot
/// tarball, `7.3.7-1-virt`, whose first part is the recipe's `pkgver`.
fn check(p: &Arch, kernel: &str) -> Result {
    if kernel.split('-').next() == Some(&p.linux) {
        return Ok(());
    }
    Err(format!(
        "pins.toml [appliance.{}] names the source of Linux {}, and Alpine {}'s kernel is {kernel}: run `cargo xtask appliance update`, or pin the source of that kernel",
        p.name, p.linux, p.alpine
    ))
}

/// The offer of the source of the image of `p`, whose kernel is `kernel`
/// ([`check`]).
pub fn offer(root: &Path, p: &Arch, kernel: &str) -> Result<String> {
    check(p, kernel)?;
    let release = &p.alpine;
    KERNEL.offer(
        root,
        release,
        &tag(release),
        ("{kernel}", kernel),
        &p.source,
    )
}

/// The offer of the source of `p`'s stub, at the package's `version`, which
/// `super::pins` holds its source's URLs to, and at the `commit` of its recipe
/// ([`super::hyperv::recipe_commit`]). It is said to be from the release's
/// branch, not the release: the package may be newer than that.
pub fn stub_offer(root: &Path, p: &Arch, version: &str, commit: &str) -> Result<String> {
    STUB.offer(
        root,
        &branch(&p.alpine),
        commit,
        ("{version}", version),
        &p.efistub_source,
    )
}

/// The tag of the release `alpine` in Alpine's tree.
fn tag(alpine: &str) -> String {
    format!("v{alpine}")
}

/// The value of an APKBUILD's variable `key`, or nothing.
fn variable<'a>(apkbuild: &'a str, key: &str) -> &'a str {
    apkbuild
        .lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
        .unwrap_or_default()
}

impl Recipe {
    /// The recipe at `rev`, a tag or a commit, for a person to read.
    fn url(&self, rev: &str) -> String {
        format!("https://github.com/{APORTS}/tree/{rev}/{}", self.path)
    }

    fn offer(
        &self,
        root: &Path,
        alpine: &str,
        rev: &str,
        version: (&str, &str),
        files: &[Download],
    ) -> Result<String> {
        let text = std::fs::read_to_string(root.join(self.offer))
            .map_err(|e| format!("cannot read {}: {e}", self.offer))?;
        self.fill(&text, alpine, rev, version, files)
    }

    /// The offer's text with its values: the package's version, by the key
    /// the text has for it, the Alpine it is from, the recipe at `rev` and the
    /// upstream files.
    fn fill(
        &self,
        text: &str,
        alpine: &str,
        rev: &str,
        version: (&str, &str),
        files: &[Download],
    ) -> Result<String> {
        let name = self.offer;
        // manifest.json and a shell's jq take it as it is.
        if !text.is_ascii() || text.contains(['"', '\\']) || text.contains(['\r', '\t']) {
            return Err(format!(
                "{name} holds a quote, a backslash, a tab, a carriage return or a character that is not ASCII: write it without"
            ));
        }
        let files = files.iter().fold(String::new(), |mut out, f| {
            let sep = if out.is_empty() { "" } else { "\n" };
            let _ = write!(out, "{sep}- {} (sha256 {})", f.url, f.sha256);
            out
        });
        let mut out = text.trim_end().to_string();
        for (key, value) in [
            version,
            ("{alpine}", alpine),
            ("{recipe}", &self.url(rev)),
            ("{files}", &files),
        ] {
            if !out.contains(key) {
                return Err(format!(
                    "{name} does not hold {key}, which the build fills in"
                ));
            }
            out = out.replace(key, value);
        }
        if out.contains(['{', '}']) {
            return Err(format!(
                "{name} holds a brace that is none of {}, {{alpine}}, {{recipe}} and {{files}}",
                version.0
            ));
        }
        Ok(out)
    }

    /// The `pkgver`, and each upstream file's URL and sha512, as the recipe
    /// gives them. A recipe that takes an upstream file this does not expect
    /// is refused: the offer would not name all of the source.
    fn read(&self, apkbuild: &str) -> Result<(String, Vec<(String, String)>)> {
        let pkgver = variable(apkbuild, "pkgver");
        let urls = (self.urls)(pkgver).ok_or_else(|| {
            format!(
                "Alpine's recipe {} has the pkgver {pkgver:?}, which is not a version this update knows the source of",
                self.path
            )
        })?;
        for line in apkbuild.lines().filter(|l| !l.trim().starts_with('#')) {
            for word in line.split([' ', '\t', '"', '\'']) {
                let url = word.split_once("::").map_or(word, |(_, url)| url);
                let url = url.strip_prefix("url=").unwrap_or(url);
                if url.contains("://") && !self.known.contains(&url) {
                    return Err(format!(
                        "Alpine's recipe {} takes {url}, which this update does not know: the source pins and {} may need it",
                        self.path, self.offer
                    ));
                }
            }
        }
        let files = urls
            .into_iter()
            .map(|url| {
                let saved = (self.saved)(url.rsplit('/').next().unwrap_or_default(), pkgver);
                let sha512 = apkbuild
                    .lines()
                    .find_map(|l| l.strip_suffix(&saved)?.strip_suffix("  "))
                    .filter(|sum| sum.len() == 128 && sum.chars().all(|c| c.is_ascii_hexdigit()))
                    .ok_or_else(|| {
                        format!("Alpine's recipe {} gives no sha512 of {saved}", self.path)
                    })?
                    .to_string();
                Ok((url, sha512))
            })
            .collect::<Result<_>>()?;
        Ok((pkgver.to_string(), files))
    }

    /// The recipe's text at `rev`.
    fn fetch(&self, cache: &Path, rev: &str) -> Result<String> {
        Cmd::new("curl", cache)
            .args(["-sSfL", "--retry", "3"])
            .args([format!(
                "https://raw.githubusercontent.com/{APORTS}/{rev}/{}/APKBUILD",
                self.path
            )])
            .read()
    }
}

/// Each of `files`, a URL and the sha512 the recipe at `rev` gives it, with the sha256 of a download that has that sha512.
fn downloads(cache: &Path, rev: &str, files: Vec<(String, String)>) -> Result<Vec<Download>> {
    files
        .into_iter()
        .map(|(url, sha512)| {
            let file = cache.join("source.part");
            Cmd::new("curl", cache)
                .args(["-sSfL", "--retry", "3", "-o"])
                .args([file.as_os_str()])
                .args([&url])
                .run()?;
            let got = digest_file(&file, "512")?;
            let sha256 = digest_file(&file, "256")?;
            let _ = std::fs::remove_file(&file);
            if got != sha512 {
                return Err(format!(
                    "{url} has sha512 {got}, and Alpine's recipe at {rev} names {sha512}"
                ));
            }
            Ok(Download { url, sha256 })
        })
        .collect()
}

/// The source of the kernel of the release `alpine`: its version, and its
/// upstream files.
pub fn fetch(cache: &Path, alpine: &str) -> Result<(String, Vec<Download>)> {
    let (linux, files) = KERNEL.read(&KERNEL.fetch(cache, &tag(alpine))?)?;
    Ok((linux, downloads(cache, &tag(alpine), files)?))
}

/// The upstream files of the stub's package at `version`, from the recipe at
/// the `commit` the package names, which the offer links.
pub fn fetch_stub(cache: &Path, commit: &str, version: &str) -> Result<Vec<Download>> {
    let files = read_stub_recipe(&STUB.fetch(cache, commit)?, commit, version)?;
    downloads(cache, commit, files)
}

/// The stub's upstream files as the recipe at `commit` gives them. It is the
/// commit the package says it was built at, so its recipe is of the package's
/// own version, whether Alpine has made a release since or not; one of another
/// is refused, as the offer would link the source of another stub.
fn read_stub_recipe(apkbuild: &str, commit: &str, version: &str) -> Result<Vec<(String, String)>> {
    let (pkgver, files) = STUB.read(apkbuild)?;
    let built = format!("{pkgver}-r{}", variable(apkbuild, "pkgrel"));
    if built != version {
        return Err(format!(
            "Alpine's systemd-efistub {version} names the commit {commit} of its recipe {}, which builds {built}: {} would link the source of another stub",
            STUB.path, STUB.offer
        ));
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The offers' texts. A checkout on Windows, where no image is built, ends
    /// its lines otherwise.
    fn text() -> String {
        include_str!("../../../appliance/source-offer.txt").replace("\r\n", "\n")
    }

    fn stub_text() -> String {
        include_str!("../../../appliance/stub-source-offer.txt").replace("\r\n", "\n")
    }

    fn fill(text: &str, p: &Arch, kernel: &str) -> Result<String> {
        let release = &p.alpine;
        KERNEL.fill(
            text,
            release,
            &tag(release),
            ("{kernel}", kernel),
            &p.source,
        )
    }

    /// The commit the package at v3.25.0 names.
    const COMMIT: &str = "50f7468187e7dd81d9359fedbac8143e5a7ceb5f";

    fn fill_stub(text: &str, p: &Arch, version: &str) -> Result<String> {
        STUB.fill(
            text,
            &branch(&p.alpine),
            COMMIT,
            ("{version}", version),
            &p.efistub_source,
        )
    }

    fn pinned() -> Arch {
        let doc = include_str!("../../../pins.toml").parse().unwrap();
        super::super::pins(&doc).unwrap().remove(0)
    }

    #[test]
    fn a_kernel_s_files_are_its_tarball_and_its_patch() {
        assert_eq!(
            urls("7.3.7").unwrap(),
            [
                "https://cdn.kernel.org/pub/linux/kernel/v7.x/linux-7.3.tar.xz",
                "https://cdn.kernel.org/pub/linux/kernel/v7.x/patch-7.3.7.xz"
            ]
        );
        // kernel.org has no patch to X.Y.0, and Alpine's recipe takes none.
        assert_eq!(
            urls("6.18.0").unwrap(),
            ["https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-6.18.tar.xz"]
        );
        assert_eq!(urls("7.3"), None);
    }

    // The links would name the source of a kernel the image does not hold.
    #[test]
    fn a_source_pin_of_another_kernel_than_the_release_s_is_refused() {
        let p = pinned();
        assert_eq!(check(&p, &format!("{}-1-virt", p.linux)), Ok(()));
        for kernel in ["7.3.70-0-virt", "6.18.1-0-virt", ""] {
            let err = check(&p, kernel).unwrap_err();
            assert!(err.contains(&format!("kernel is {kernel}:")), "{err}");
        }
    }

    // The text itself is for people to word; what holds it to the licence's
    // terms and to the pins is not theirs to lose.
    #[test]
    fn the_offer_names_the_licence_the_source_and_its_terms() {
        let p = pinned();
        let kernel = format!("{}-1-virt", p.linux);
        let text = fill(&text(), &p, &kernel).unwrap();
        for want in [
            "GNU General Public License, version 2",
            "three years",
            "anyone who asks",
            "no more than the cost",
            "https://github.com/buildwarden/buildwarden-relay/issues",
            &kernel,
            &format!(
                "https://github.com/alpinelinux/aports/tree/v{}/main/linux-lts",
                p.alpine
            ),
        ] {
            assert!(text.contains(want), "{want:?} is not in\n{text}");
        }
        assert_eq!(p.source.len(), urls(&p.linux).unwrap().len());
        for f in &p.source {
            assert!(
                text.contains(&format!("\n- {} (sha256 {})\n", f.url, f.sha256)),
                "{text}"
            );
        }
    }

    // The same of the stub's: its own licence, its package's version, and the
    // recipe and the upstream file that package is built from. The recipe is
    // linked at the package's commit and not at the release's tag, which need
    // not have the recipe of a package built again since (Jeff, q1); so the
    // text says the package is from the branch.
    #[test]
    fn the_stub_s_offer_names_the_licence_the_source_and_its_terms() {
        let p = pinned();
        let version =
            super::super::hyperv::efistub_version(&p.efistub.as_ref().unwrap().url, &p.alpine)
                .unwrap();
        let text = fill_stub(&stub_text(), &p, &version).unwrap();
        for want in [
            "GNU Lesser General Public License, version 2.1 or later",
            "three years",
            "anyone who asks",
            "no more than the cost",
            "https://github.com/buildwarden/buildwarden-relay/issues",
            &format!(
                "systemd-efistub {version}, from Alpine {},",
                branch(&p.alpine)
            ),
            &format!("\n- https://github.com/alpinelinux/aports/tree/{COMMIT}/main/systemd-boot\n"),
        ] {
            assert!(text.contains(want), "{want:?} is not in\n{text}");
        }
        let [source] = &p.efistub_source[..] else {
            panic!("systemd's tarball alone: {:?}", p.efistub_source)
        };
        assert!(
            text.contains(&format!("\n- {} (sha256 {})\n", source.url, source.sha256)),
            "{text}"
        );
    }

    #[test]
    fn a_text_the_build_cannot_fill_in_is_refused() {
        type Fill = fn(&str, &Arch, &str) -> Result<String>;
        let p = pinned();
        let texts: [(String, Fill, &str); 2] = [
            (text(), fill, "appliance/source-offer.txt"),
            (stub_text(), fill_stub, "appliance/stub-source-offer.txt"),
        ];
        for (good, fill, name) in texts {
            for (bad, why) in [
                (good.replace("{files}", ""), "does not hold {files}"),
                (format!("{good}{{release}}"), "holds a brace"),
                (format!("{good}\"as is\""), "holds a quote"),
            ] {
                let err = fill(&bad, &p, "7.3.7-1-virt").unwrap_err();
                assert!(err.starts_with(name) && err.contains(why), "{err}");
            }
        }
    }

    /// What the update reads of Alpine's recipe at v3.25.0, its sums cut to
    /// two repeated digits.
    fn recipe(pkgver: &str) -> String {
        let (tarball, patch) = ("14".repeat(64), "58".repeat(64));
        let base = pkgver.rsplit_once('.').unwrap().0;
        format!(
            r#"pkgname=linux-$_flavor
pkgver={pkgver}
_kernver=${{pkgver%.*}}
url="https://www.kernel.org"
source="https://cdn.kernel.org/pub/linux/kernel/v${{pkgver%%.*}}.x/linux-$_kernver.tar.xz
	0002-x86-Compress-vmlinux-with-zstd-19-instead-of-22.patch
	virt.x86_64.config
	"
	source="patch-$pkgver.patch.xz::https://cdn.kernel.org/pub/linux/kernel/v${{pkgver%%.*}}.x/patch-$pkgver.xz $source"
	# http://kernel.ubuntu.com/a-comment-s
sha512sums="
{patch}  patch-{pkgver}.patch.xz
{tarball}  linux-{base}.tar.xz
"
"#
        )
    }

    #[test]
    fn the_recipe_gives_the_version_and_each_file_s_sum() {
        let (linux, files) = KERNEL.read(&recipe("7.3.7")).unwrap();
        assert_eq!(linux, "7.3.7");
        let urls = urls("7.3.7").unwrap();
        assert_eq!(
            files,
            [
                (urls[0].clone(), "14".repeat(64)),
                (urls[1].clone(), "58".repeat(64))
            ]
        );
    }

    #[test]
    fn a_recipe_with_a_file_unknown_here_is_refused() {
        let text = recipe("7.3.7");
        let more = text.replace(
            "\tvirt.x86_64.config",
            "\tfw.tar.xz::https://example.org/fw-1.tar.xz\n\tvirt.x86_64.config",
        );
        let err = KERNEL.read(&more).unwrap_err();
        assert!(
            err.contains("takes https://example.org/fw-1.tar.xz"),
            "{err}"
        );
        let err = KERNEL
            .read(&text.replace("  linux-7.3.tar.xz", "  linux-7.3.tar.zst"))
            .unwrap_err();
        assert!(err.contains("no sha512 of linux-7.3.tar.xz"), "{err}");
        let err = KERNEL.read("pkgname=x\n").unwrap_err();
        assert!(err.contains("the pkgver \"\""), "{err}");
    }

    /// What the update reads of the stub's recipe at v3.25.0, its sums cut to
    /// two repeated digits.
    fn stub_recipe(pkgver: &str, pkgrel: &str) -> String {
        let (tarball, hook) = ("11".repeat(64), "53".repeat(64));
        format!(
            r#"pkgname=systemd-boot
pkgver={pkgver}
pkgrel={pkgrel}
url="https://systemd.io/"
source="
	systemd-$pkgver.tar.gz::https://github.com/systemd/systemd/archive/refs/tags/v$pkgver.tar.gz
	ukify.hook
	"
		-Dsbat-distro-url="https://alpinelinux.org/" \
sha512sums="
{tarball}  systemd-{pkgver}.tar.gz
{hook}  ukify.hook
"
"#
        )
    }

    #[test]
    fn the_stub_s_recipe_gives_systemd_s_tarball_and_its_sum() {
        let read = |pkgver, pkgrel, version| {
            read_stub_recipe(&stub_recipe(pkgver, pkgrel), COMMIT, version)
        };
        assert_eq!(
            read("262.2", "0", "262.2-r0").unwrap(),
            [(
                "https://github.com/systemd/systemd/archive/refs/tags/v262.2.tar.gz".to_string(),
                "11".repeat(64)
            )]
        );
        // systemd's first release of a version has one number.
        assert_eq!(read("263", "1", "263-r1").unwrap().len(), 1);
        // A package Alpine built again since its release, whose recipe at its
        // commit is its own: nothing to wait for.
        assert_eq!(read("262.2", "1", "262.2-r1").unwrap().len(), 1);
        // The recipe of another build than the package is still refused, by
        // its systemd or by its pkgrel: the offer links the source of the very
        // stub the image holds.
        for version in ["262.3-r0", "262.2-r1"] {
            let err = read("262.2", "0", version).unwrap_err();
            assert!(
                err.contains(&format!(
                    "systemd-efistub {version} names the commit {COMMIT} of its recipe main/systemd-boot, which builds 262.2-r0:"
                )),
                "{err}"
            );
        }
        let err = read("263_rc1", "0", "263_rc1-r0").unwrap_err();
        assert!(err.contains("the pkgver \"263_rc1\""), "{err}");
    }

    // The offer would not name all of the stub's source.
    #[test]
    fn a_stub_s_recipe_with_a_file_unknown_here_is_refused() {
        let text = stub_recipe("262.2", "0").replace(
            "\tukify.hook\n",
            "\tukify.hook\n\thttps://example.org/fix.patch\n",
        );
        let err = read_stub_recipe(&text, COMMIT, "262.2-r0").unwrap_err();
        assert!(
            err.contains("main/systemd-boot takes https://example.org/fix.patch")
                && err.contains("appliance/stub-source-offer.txt may need it"),
            "{err}"
        );
    }
}
