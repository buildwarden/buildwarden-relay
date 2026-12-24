//! The pinned firecracker, which the conformance harness's `firecracker`
//! launcher runs: pins.toml `[firecracker]` names one release by its version
//! and, for `x86_64`, its archive by URL and sha256. `conformance build`, on
//! Linux on `x86_64` where a target uses that launcher, fetches the archive into
//! `target/conformance/cache`, checks its sha256 before it opens it, as
//! `appliance build` does its downloads, and writes its one program to
//! [`BINARY`]. A run then does not depend on what the machine has. Nothing
//! ships it: it is contributor tooling, as qemu is.

use std::collections::BTreeSet;
use std::path::Path;

use toml::{Table, Value};

use crate::Result;
use crate::appliance::{self, Download};
use crate::cmd::Cmd;

/// Where `conformance build` writes firecracker, beside the suites and
/// vzrun; the firecracker target names it.
pub const BINARY: &str = "target/conformance/bin/firecracker";

/// Where firecracker's releases are.
const RELEASES: &str = "https://github.com/firecracker-microvm/firecracker/releases/download";

/// The `[firecracker]` pin.
#[derive(Debug, PartialEq, Eq)]
pub struct Pin {
    /// The release, `X.Y.Z`.
    pub version: String,
    /// Its archive for `x86_64`, the one architecture a firecracker target
    /// runs on.
    pub x86_64: Download,
}

/// The URL of the `x86_64` archive of the release `version`, the one the
/// project's release layout gives it.
fn archive_url(version: &str) -> String {
    format!("{RELEASES}/v{version}/firecracker-v{version}-x86_64.tgz")
}

/// The `[firecracker]` pin, read from pins.toml's text: exactly `version`, a
/// point release, and `x86_64`, its archive's URL and sha256. Every key is
/// required, and each wrong one is refused by name.
pub fn pin(doc: &Table) -> Result<Pin> {
    let at = "pins.toml [firecracker]";
    let t = doc
        .get("firecracker")
        .and_then(Value::as_table)
        .ok_or("pins.toml has no table [firecracker]")?;
    let keys: BTreeSet<&str> = t.keys().map(String::as_str).collect();
    let want = BTreeSet::from(["version", "x86_64"]);
    if keys != want {
        return Err(format!(
            "{at} has the keys {keys:?}; it has exactly {want:?}"
        ));
    }
    let version = t
        .get("version")
        .and_then(Value::as_str)
        .filter(|v| appliance::point_release(v).is_some())
        .ok_or_else(|| format!("{at} version is not a release X.Y.Z"))?
        .to_string();
    let x86_64 = appliance::download(t.get("x86_64"), &format!("{at} x86_64"), RELEASES)?;
    let want = archive_url(&version);
    if x86_64.url != want {
        return Err(format!(
            "{at}: the url {:?} is not {want:?}, the archive of version {version}",
            x86_64.url
        ));
    }
    Ok(Pin { version, x86_64 })
}

/// Fetches the pinned firecracker to [`BINARY`], on a host of `arch`: on
/// `x86_64` the archive, checked against its sha256 before it is opened, and
/// its one program; on any other, nothing, which it says.
pub fn fetch(root: &Path, arch: &str) -> Result {
    if arch != "x86_64" {
        println!("conformance: firecracker is pinned for x86_64 alone, so none is fetched");
        return Ok(());
    }
    let pin = pin(&crate::pins::read_toml(&root.join("pins.toml"))?)?;
    let cache = root.join("target/conformance/cache");
    std::fs::create_dir_all(&cache)
        .map_err(|e| format!("cannot create {}: {e}", cache.display()))?;
    let archive = appliance::fetch(&cache, &pin.x86_64)?;
    // The archive holds its release's tools in one directory; only
    // firecracker is taken, into a directory of its own, so that nothing
    // of an earlier extraction is mistaken for it.
    let v = &pin.version;
    let member = format!("release-v{v}-x86_64/firecracker-v{v}-x86_64");
    let work = cache.join(format!("firecracker-v{v}"));
    if work.exists() {
        std::fs::remove_dir_all(&work)
            .map_err(|e| format!("cannot remove {}: {e}", work.display()))?;
    }
    std::fs::create_dir_all(&work).map_err(|e| format!("cannot create {}: {e}", work.display()))?;
    Cmd::new("tar", &work)
        .args(["-xzf"])
        .args([archive.as_os_str()])
        .args([&member])
        .run()
        .map_err(|e| format!("{e}: the archive of firecracker v{v} has no {member}"))?;
    let out = root.join(BINARY);
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    std::fs::rename(work.join(&member), &out)
        .map_err(|e| format!("cannot move firecracker to {}: {e}", out.display()))?;
    println!("conformance: built {BINARY} (firecracker v{v})");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIN: &str = r#"
[firecracker]
version = "1.17.0"
x86_64 = { url = "https://github.com/firecracker-microvm/firecracker/releases/download/v1.17.0/firecracker-v1.17.0-x86_64.tgz", sha256 = "06094a1108ae9e82aa4c23a775aa92758f53f1175d422270d9d6162cb9ade558" }
"#;

    fn read(text: &str) -> Result<Pin> {
        pin(&text.parse::<Table>().unwrap())
    }

    #[test]
    fn this_repository_s_pin_passes() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let doc = crate::pins::read_toml(&root.join("pins.toml")).unwrap();
        assert_eq!(pin(&doc).unwrap().version, "1.17.0");
        assert_eq!(read(PIN).unwrap(), pin(&doc).unwrap());
    }

    // Each wrong form is refused, by the key it is wrong in.
    #[test]
    fn a_pin_of_another_form_is_refused_by_name() {
        let other = "https://github.com/firecracker-microvm/firecracker/releases/download/v1.18.0/firecracker-v1.18.0-x86_64.tgz";
        for (text, want) in [
            (String::new(), "pins.toml has no table [firecracker]".to_string()),
            (
                PIN.replace("version = \"1.17.0\"\n", ""),
                "pins.toml [firecracker] has the keys {\"x86_64\"}; it has exactly {\"version\", \"x86_64\"}".to_string(),
            ),
            (
                format!("{PIN}aarch64 = \"x\"\n"),
                "has the keys {\"aarch64\", \"version\", \"x86_64\"}".to_string(),
            ),
            (
                PIN.replace("\"1.17.0\"", "\"v1.17.0\""),
                "pins.toml [firecracker] version is not a release X.Y.Z".to_string(),
            ),
            (
                PIN.replace("\"1.17.0\"", "\"1.17\""),
                "version is not a release X.Y.Z".to_string(),
            ),
            (
                PIN.replace("\"1.17.0\"", "\"1.18.0\""),
                format!(
                    "pins.toml [firecracker]: the url {:?} is not {other:?}, the archive of version 1.18.0",
                    archive_url("1.17.0")
                ),
            ),
            (
                PIN.replace("https://github.com/", "https://example.com/"),
                format!("pins.toml [firecracker] x86_64 url {:?} is not under {RELEASES}/", archive_url("1.17.0").replace("https://github.com/", "https://example.com/")),
            ),
            (
                PIN.replace("06094a11", "06094A11"),
                "pins.toml [firecracker] x86_64 sha256 ".to_string(),
            ),
            (
                PIN.replace("ade558", "ade5"),
                "is not 64 lowercase hex digits".to_string(),
            ),
            (
                PIN.replace(", sha256 = ", ", size = 1, sha256 = "),
                "pins.toml [firecracker] x86_64 has the keys".to_string(),
            ),
        ] {
            let err = read(&text).unwrap_err();
            assert!(err.contains(&want), "{text}: {err}");
        }
    }

    // An archive whose sha256 is not the pin's is refused before it is
    // opened, and removed, in the appliance's words.
    #[test]
    fn an_archive_of_another_sha256_is_refused_and_removed() {
        let cache = std::env::temp_dir().join(format!("xtask-firecracker-{}", std::process::id()));
        std::fs::create_dir_all(&cache).unwrap();
        let pin = read(PIN).unwrap();
        // The cached name fetch looks for, so that nothing is downloaded.
        let cached = cache.join(format!(
            "{}-firecracker-v1.17.0-x86_64.tgz",
            &pin.x86_64.sha256[..16]
        ));
        std::fs::write(&cached, b"not the archive").unwrap();
        let err = appliance::fetch(&cache, &pin.x86_64).unwrap_err();
        assert!(
            err.starts_with(&format!("{} has sha256 ", archive_url("1.17.0")))
                && err.ends_with(&format!(
                    "and pins.toml names {}: it was removed; the pin or the download is wrong",
                    pin.x86_64.sha256
                )),
            "{err}"
        );
        assert!(!cached.exists());
        std::fs::remove_dir_all(&cache).unwrap();
    }

    #[test]
    fn another_architecture_fetches_nothing() {
        let root = std::env::temp_dir().join("xtask-firecracker-none");
        assert_eq!(fetch(&root, "aarch64"), Ok(()));
        assert!(!root.join(BINARY).exists());
    }
}
