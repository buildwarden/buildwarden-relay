//! Where the source of the appliance's kernel is, and what is said of it.
//! The kernel is Alpine's, under the GNU General Public License, version 2,
//! and a release that carries it links its source and offers it in writing
//! (docs/running.md, "The appliance"): the text is appliance/source-offer.txt
//! alone, which the appliance's manifest.json holds with its values filled
//! in and the release's notes take from there.
//!
//! The source is Alpine's recipe, at the tag of the pinned release, and the
//! upstream files the recipe names. pins.toml holds those files' URLs and
//! sha256s beside the netboot tarball's, since the recipe gives sha512s
//! alone. `appliance build` fetches none of them.

use std::fmt::Write as _;
use std::path::Path;

use super::{Arch, Download, digest_file, point_release};
use crate::Result;
use crate::cmd::Cmd;

/// Where kernel.org has the kernel's releases, by major version.
pub const KERNEL_ORG: &str = "https://cdn.kernel.org/pub/linux/kernel";

/// Alpine's own mirror of its recipes on GitHub, which serves a file of a
/// tag by URL alone, and the recipe that builds linux-virt.
const APORTS: &str = "alpinelinux/aports";
const RECIPE: &str = "main/linux-lts";

/// The recipe of the release `alpine`, for a person to read.
fn recipe_url(alpine: &str) -> String {
    format!("https://github.com/{APORTS}/tree/v{alpine}/{RECIPE}")
}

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
    let text = std::fs::read_to_string(root.join("appliance/source-offer.txt"))
        .map_err(|e| format!("cannot read appliance/source-offer.txt: {e}"))?;
    fill(&text, p, kernel)
}

/// appliance/source-offer.txt with the values of `p` and of its kernel.
fn fill(text: &str, p: &Arch, kernel: &str) -> Result<String> {
    // manifest.json and a shell's jq take it as it is.
    if !text.is_ascii() || text.contains(['"', '\\']) || text.contains(['\r', '\t']) {
        return Err(
            "appliance/source-offer.txt holds a quote, a backslash, a tab, a carriage return or a character that is not ASCII: write it without".into(),
        );
    }
    let files = p.source.iter().fold(String::new(), |mut out, f| {
        let sep = if out.is_empty() { "" } else { "\n" };
        let _ = write!(out, "{sep}- {} (sha256 {})", f.url, f.sha256);
        out
    });
    let mut out = text.trim_end().to_string();
    for (key, value) in [
        ("{kernel}", kernel),
        ("{alpine}", &p.alpine),
        ("{recipe}", &recipe_url(&p.alpine)),
        ("{files}", &files),
    ] {
        if !out.contains(key) {
            return Err(format!(
                "appliance/source-offer.txt does not hold {key}, which the build fills in"
            ));
        }
        out = out.replace(key, value);
    }
    if out.contains(['{', '}']) {
        return Err(
            "appliance/source-offer.txt holds a brace that is none of {kernel}, {alpine}, {recipe} and {files}".into(),
        );
    }
    Ok(out)
}

/// The kernel's version, and each upstream file's URL and sha512, as
/// Alpine's recipe gives them. A recipe that takes an upstream file this
/// does not expect is refused: the offer would not name all of the source.
fn read_recipe(apkbuild: &str) -> Result<(String, Vec<(String, String)>)> {
    let linux = apkbuild
        .lines()
        .find_map(|l| l.strip_prefix("pkgver="))
        .unwrap_or_default();
    let urls = urls(linux)
        .ok_or_else(|| format!("Alpine's recipe has the pkgver {linux:?}, not X.Y.Z"))?;
    // The recipe's own words for those of `urls`, and for the project's page.
    let known = [
        "https://cdn.kernel.org/pub/linux/kernel/v${pkgver%%.*}.x/linux-$_kernver.tar.xz",
        "https://cdn.kernel.org/pub/linux/kernel/v${pkgver%%.*}.x/patch-$pkgver.xz",
        "https://www.kernel.org",
    ];
    for line in apkbuild.lines().filter(|l| !l.trim().starts_with('#')) {
        for word in line.split([' ', '\t', '"', '\'']) {
            let url = word.split_once("::").map_or(word, |(_, url)| url);
            let url = url.strip_prefix("url=").unwrap_or(url);
            if url.contains("://") && !known.contains(&url) {
                return Err(format!(
                    "Alpine's recipe takes {url}, which this update does not know: the source pins and appliance/source-offer.txt may need it"
                ));
            }
        }
    }
    let files = urls
        .into_iter()
        .map(|url| {
            let name = url.rsplit('/').next().unwrap_or_default();
            // The recipe saves the patch as patch-X.Y.Z.patch.xz.
            let saved = if name.starts_with("patch-") {
                name.replace(".xz", ".patch.xz")
            } else {
                name.to_string()
            };
            let sha512 = apkbuild
                .lines()
                .find_map(|l| l.strip_suffix(&saved)?.strip_suffix("  "))
                .filter(|sum| sum.len() == 128 && sum.chars().all(|c| c.is_ascii_hexdigit()))
                .ok_or_else(|| format!("Alpine's recipe gives no sha512 of {saved}"))?
                .to_string();
            Ok((url, sha512))
        })
        .collect::<Result<_>>()?;
    Ok((linux.to_string(), files))
}

/// The source of the kernel of the release `alpine`: its version, and its
/// upstream files with the sha256 of each, computed from a download that has
/// the sha512 the recipe gives.
pub fn fetch(cache: &Path, alpine: &str) -> Result<(String, Vec<Download>)> {
    let apkbuild = Cmd::new("curl", cache)
        .args(["-sSfL", "--retry", "3"])
        .args([format!(
            "https://raw.githubusercontent.com/{APORTS}/v{alpine}/{RECIPE}/APKBUILD"
        )])
        .read()?;
    let (linux, files) = read_recipe(&apkbuild)?;
    let files = files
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
                    "{url} has sha512 {got}, and Alpine {alpine}'s recipe names {sha512}"
                ));
            }
            Ok(Download { url, sha256 })
        })
        .collect::<Result<_>>()?;
    Ok((linux, files))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The offer's text. A checkout on Windows, where no image is built, ends
    /// its lines otherwise.
    fn text() -> String {
        include_str!("../../../appliance/source-offer.txt").replace("\r\n", "\n")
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
            &recipe_url(&p.alpine),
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

    #[test]
    fn a_text_the_build_cannot_fill_in_is_refused() {
        let p = pinned();
        let good = text();
        for (bad, why) in [
            (good.replace("{files}", ""), "does not hold {files}"),
            (format!("{good}{{release}}"), "holds a brace"),
            (format!("{good}\"as is\""), "holds a quote"),
        ] {
            let err = fill(&bad, &p, "7.3.7-1-virt").unwrap_err();
            assert!(err.contains(why), "{err}");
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
        let (linux, files) = read_recipe(&recipe("7.3.7")).unwrap();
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
        let err = read_recipe(&more).unwrap_err();
        assert!(
            err.contains("takes https://example.org/fw-1.tar.xz"),
            "{err}"
        );
        let err =
            read_recipe(&text.replace("  linux-7.3.tar.xz", "  linux-7.3.tar.zst")).unwrap_err();
        assert!(err.contains("no sha512 of linux-7.3.tar.xz"), "{err}");
        let err = read_recipe("pkgname=x\n").unwrap_err();
        assert!(err.contains("the pkgver \"\""), "{err}");
    }
}
