//! relay-core's truststores (`relay-guest-api` GUEST-59, GUEST-60) read by
//! the tools a build uses: `keytool` lists each as one trusted-certificate
//! entry, `warden`, whose SHA-256 fingerprint is the authority's, and checks
//! its integrity under `changeit`; OpenSSL reads the PKCS #12 store under
//! `changeit`, gives the certificate back, and refuses another password.
//!
//! Where a tool is not found, or does not run (macOS's /usr/bin/keytool is
//! a stub without a JDK), its part says so and is skipped, not passed;
//! `RELAY_REQUIRE_TRUSTSTORE_TOOLS=1`, which CI's ubuntu-24.04 test job
//! sets, makes that a failure, so a job that should have the tools cannot
//! pass without them.

use std::path::{Path, PathBuf};
use std::process::Command;

use relay_core::clock::{Clock as _, SystemClock};
use relay_core::tls::Authority;
use relay_core::truststore::{self, PASSWORD};

/// A fresh authority and both its stores, written to a directory of their
/// own under the system's temporary directory.
struct Stores {
    dir: PathBuf,
    pem: String,
    fingerprint: String,
}

impl Stores {
    fn new(name: &str) -> Result<Self, String> {
        let authority = Authority::new(SystemClock.now(), None)?;
        let der = authority.der().to_vec();
        let dir =
            std::env::temp_dir().join(format!("relay-truststore-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let jks = truststore::jks(&der, authority.not_before() * 1000)?;
        std::fs::write(dir.join("ca.jks"), jks).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("ca.p12"), truststore::pkcs12(&der)).map_err(|e| e.to_string())?;
        // keytool prints the fingerprint as upper-case hex pairs and colons.
        let fingerprint = authority
            .fingerprint()
            .as_bytes()
            .chunks(2)
            .map(|pair| String::from_utf8_lossy(pair).to_uppercase())
            .collect::<Vec<_>>()
            .join(":");
        Ok(Self {
            dir,
            pem: authority.pem().to_owned(),
            fingerprint,
        })
    }
}

impl Drop for Stores {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Whether `program` runs with `args`; otherwise the test is skipped with
/// a message, or fails when the tools are required.
fn runs(program: &str, args: &[&str]) -> bool {
    let ok = Command::new(program)
        .args(args)
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok {
        let message = format!("{program} {} does not run here", args.join(" "));
        assert!(
            std::env::var("RELAY_REQUIRE_TRUSTSTORE_TOOLS").as_deref() != Ok("1"),
            "{message} (RELAY_REQUIRE_TRUSTSTORE_TOOLS=1)"
        );
        eprintln!("skipped: {message}");
    }
    ok
}

/// Runs `program` with `args`: whether it succeeded, and what it printed;
/// a program that cannot start is a failure that says so.
fn run(program: &str, args: &[&str]) -> (bool, String) {
    let out = match Command::new(program).args(args).output() {
        Ok(out) => out,
        Err(e) => return (false, format!("{program} does not start: {e}")),
    };
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

/// `p` as an argument; the temporary directory's path is UTF-8 where these
/// tests run, and a path that is not is passed lossily and fails visibly.
fn path(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

#[test]
fn keytool_lists_each_store_as_the_one_trusted_certificate_warden() {
    if !runs("keytool", &["-help"]) {
        return;
    }
    let stores = Stores::new("keytool").unwrap();
    for (file, kind) in [("ca.jks", "JKS"), ("ca.p12", "PKCS12")] {
        let store = stores.dir.join(file);
        let (ok, out) = run(
            "keytool",
            &[
                "-list",
                "-v",
                "-storetype",
                kind,
                "-keystore",
                &path(&store),
                "-storepass",
                PASSWORD,
            ],
        );
        assert!(ok, "keytool -list -storetype {kind}:\n{out}");
        for want in [
            "Your keystore contains 1 entry",
            "Alias name: warden",
            "Entry type: trustedCertEntry",
            &format!("SHA256: {}", stores.fingerprint),
        ] {
            assert!(
                out.contains(want),
                "keytool -list -storetype {kind} does not say {want:?}:\n{out}"
            );
        }
        // The digest or MAC is checked: another password is refused.
        let (ok, out) = run(
            "keytool",
            &[
                "-list",
                "-storetype",
                kind,
                "-keystore",
                &path(&store),
                "-storepass",
                "wrong-password",
            ],
        );
        assert!(
            !ok,
            "keytool -list -storetype {kind} read the store under a wrong password:\n{out}"
        );
    }
}

#[test]
fn openssl_reads_the_pkcs12_store_under_changeit_alone() {
    if !runs("openssl", &["version"]) {
        return;
    }
    let stores = Stores::new("openssl").unwrap();
    let store = stores.dir.join("ca.p12");
    let pass = format!("pass:{PASSWORD}");
    let (ok, out) = run(
        "openssl",
        &["pkcs12", "-in", &path(&store), "-passin", &pass, "-nokeys"],
    );
    assert!(ok, "openssl pkcs12 -nokeys:\n{out}");
    // The PEM OpenSSL gives is the authority's, line for line.
    let body: String = stores
        .pem
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .collect();
    let given: String = out
        .lines()
        .skip_while(|l| !l.starts_with("-----BEGIN CERTIFICATE"))
        .filter(|l| !l.starts_with("-----"))
        .collect();
    assert_eq!(
        given, body,
        "openssl pkcs12 -nokeys gave another certificate:\n{out}"
    );
    let (ok, out) = run(
        "openssl",
        &[
            "pkcs12",
            "-in",
            &path(&store),
            "-passin",
            "pass:wrong",
            "-nokeys",
        ],
    );
    assert!(
        !ok,
        "openssl pkcs12 read the store under a wrong password:\n{out}"
    );
}
