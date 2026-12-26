//! The release's container image as `release manifest` reads it: a tar file
//! of an OCI image layout (buildwarden-specs' relay-shape-oci-image,
//! OCIIMAGE-3), as `docker save --platform` writes one. It reads only what
//! the manifest names: the digest of the layout's one image manifest, and
//! that image's platform. The shape's suite, which `release check` runs,
//! checks the rest: every blob's digest, and that the image is the binary
//! alone.

use std::collections::BTreeMap;

use crate::Result;

/// The media type of an image manifest (the OCI Image Format Specification).
const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";

/// The digest, `sha256:<hex>`, of the one image manifest of the layout in
/// `archive`, a tar file, whose configuration is for `linux/<arch>`. Anything
/// else is an error that says what the archive is instead.
pub fn image_digest(archive: &[u8], arch: &str) -> Result<String> {
    let files = untar(archive)?;
    let file = |name: &str| files.get(name).ok_or_else(|| format!("it has no {name}"));
    file("oci-layout")?;
    let index = parse(file("index.json")?).map_err(|e| format!("its index.json: {e}"))?;
    let manifests = index.get("manifests").and_then(Json::array).unwrap_or(&[]);
    let [descriptor] = manifests else {
        return Err(format!(
            "its index.json names {} descriptors, not one",
            manifests.len()
        ));
    };
    let media = descriptor.get("mediaType").and_then(Json::string);
    if media != Some(MANIFEST) {
        return Err(format!(
            "its index.json names a {}, not an image manifest: save one platform's image, as `docker save --platform linux/{arch}` does",
            media.unwrap_or("descriptor with no mediaType")
        ));
    }
    let digest = blob_name(descriptor)?;
    let manifest = parse(file(&format!("blobs/sha256/{digest}"))?)
        .map_err(|e| format!("its image manifest: {e}"))?;
    let config = manifest
        .get("config")
        .ok_or_else(|| "its image manifest names no configuration".to_owned())
        .and_then(blob_name)?;
    let config = parse(file(&format!("blobs/sha256/{config}"))?)
        .map_err(|e| format!("its configuration: {e}"))?;
    let platform = |key: &str| config.get(key).and_then(Json::string).unwrap_or("");
    let (os, of) = (platform("os"), platform("architecture"));
    if os != "linux" || of != arch {
        return Err(format!("its image is for {os}/{of}"));
    }
    Ok(format!("sha256:{digest}"))
}

/// The hexadecimal digest of the blob a descriptor names.
fn blob_name(descriptor: &Json) -> Result<&str> {
    descriptor
        .get("digest")
        .and_then(Json::string)
        .and_then(|d| d.strip_prefix("sha256:"))
        .filter(|h| h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .ok_or_else(|| "a descriptor's digest is not sha256:<64 hexadecimal digits>".into())
}

/// The regular files of a tar file, by name: ustar's, with a prefix, and
/// the long names of GNU's and of pax headers.
fn untar(b: &[u8]) -> Result<BTreeMap<String, &[u8]>> {
    let mut files = BTreeMap::new();
    let mut at = 0;
    let mut long: Option<String> = None;
    let field = |h: &[u8], from: usize, len: usize| {
        let f = &h[from..from + len];
        let end = f.iter().position(|&c| c == 0).unwrap_or(len);
        String::from_utf8_lossy(&f[..end]).into_owned()
    };
    while at + 512 <= b.len() {
        let h = &b[at..at + 512];
        if h.iter().all(|&c| c == 0) {
            return Ok(files);
        }
        let size = field(h, 124, 12);
        let size = u64::from_str_radix(size.trim_matches(|c: char| c == ' ' || c == '\0'), 8)
            .map_err(|_| format!("not a tar file: the size {size:?} at byte {at}"))?;
        let size = usize::try_from(size).map_err(|_| "not a tar file: a size too large")?;
        let data = b
            .get(at + 512..at + 512 + size)
            .ok_or("not a tar file: it is cut short")?;
        let prefix = field(h, 345, 155);
        let mut name = field(h, 0, 100);
        if !prefix.is_empty() {
            name = format!("{prefix}/{name}");
        }
        match h[156] {
            b'L' => long = Some(String::from_utf8_lossy(data).trim_end_matches('\0').into()),
            b'x' => {
                long = String::from_utf8_lossy(data)
                    .lines()
                    .find_map(|l| l.split_once(" path=").map(|(_, p)| p.to_owned()));
            }
            t => {
                let name = long.take().unwrap_or(name);
                if t == b'0' || t == 0 {
                    files.insert(name.trim_start_matches("./").to_owned(), data);
                }
            }
        }
        at += 512 + size.div_ceil(512) * 512;
    }
    Err("not a tar file: it has no end".into())
}

/// A JSON value, as far as the layout's documents need one.
#[derive(Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Json>),
    Object(BTreeMap<String, Json>),
}

impl Json {
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(m) => m.get(key),
            _ => None,
        }
    }

    pub fn string(&self) -> Option<&str> {
        match self {
            Json::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(a) => Some(a),
            _ => None,
        }
    }
}

/// Parses a JSON document (RFC 8259).
pub fn parse(b: &[u8]) -> Result<Json> {
    let text = std::str::from_utf8(b).map_err(|_| "not UTF-8")?;
    let mut p = Parser {
        s: text.as_bytes(),
        at: 0,
    };
    let v = p.value(0)?;
    p.space();
    if p.at != p.s.len() {
        return Err(format!("not JSON: more after the value, at byte {}", p.at));
    }
    Ok(v)
}

struct Parser<'a> {
    s: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn space(&mut self) {
        while matches!(self.s.get(self.at), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn err<T>(&self, what: &str) -> Result<T> {
        Err(format!("not JSON: {what} at byte {}", self.at))
    }

    fn eat(&mut self, c: u8) -> bool {
        self.space();
        if self.s.get(self.at) == Some(&c) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn value(&mut self, depth: usize) -> Result<Json> {
        if depth > 64 {
            return self.err("nested too deep");
        }
        self.space();
        let rest = &self.s[self.at..];
        for (word, v) in [
            ("null", Json::Null),
            ("true", Json::Bool(true)),
            ("false", Json::Bool(false)),
        ] {
            if rest.starts_with(word.as_bytes()) {
                self.at += word.len();
                return Ok(v);
            }
        }
        match rest.first() {
            Some(b'"') => self.string().map(Json::String),
            Some(b'[') => {
                self.at += 1;
                let mut a = Vec::new();
                if self.eat(b']') {
                    return Ok(Json::Array(a));
                }
                loop {
                    a.push(self.value(depth + 1)?);
                    if self.eat(b']') {
                        return Ok(Json::Array(a));
                    }
                    if !self.eat(b',') {
                        return self.err("no , or ]");
                    }
                }
            }
            Some(b'{') => {
                self.at += 1;
                let mut m = BTreeMap::new();
                if self.eat(b'}') {
                    return Ok(Json::Object(m));
                }
                loop {
                    self.space();
                    let k = self.string()?;
                    if !self.eat(b':') {
                        return self.err("no :");
                    }
                    let v = self.value(depth + 1)?;
                    if m.insert(k, v).is_some() {
                        return self.err("a key given twice");
                    }
                    if self.eat(b'}') {
                        return Ok(Json::Object(m));
                    }
                    if !self.eat(b',') {
                        return self.err("no , or }");
                    }
                }
            }
            Some(b'-' | b'0'..=b'9') => {
                let start = self.at;
                while matches!(
                    self.s.get(self.at),
                    Some(b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
                ) {
                    self.at += 1;
                }
                let n = std::str::from_utf8(&self.s[start..self.at]).unwrap_or_default();
                n.parse()
                    .map(Json::Number)
                    .or_else(|_| self.err("a malformed number"))
            }
            _ => self.err("no value"),
        }
    }

    fn string(&mut self) -> Result<String> {
        if self.s.get(self.at) != Some(&b'"') {
            return self.err("no string");
        }
        self.at += 1;
        let mut out = Vec::new();
        loop {
            match self.s.get(self.at) {
                None => return self.err("a string with no end"),
                Some(b'"') => {
                    self.at += 1;
                    return String::from_utf8(out).or_else(|_| self.err("a string not UTF-8"));
                }
                Some(b'\\') => {
                    let c = self.s.get(self.at + 1).copied();
                    self.at += 2;
                    let unescaped = match c {
                        Some(b'"') => '"',
                        Some(b'\\') => '\\',
                        Some(b'/') => '/',
                        Some(b'b') => '\u{8}',
                        Some(b'f') => '\u{c}',
                        Some(b'n') => '\n',
                        Some(b'r') => '\r',
                        Some(b't') => '\t',
                        Some(b'u') => {
                            let hex = self
                                .s
                                .get(self.at..self.at + 4)
                                .and_then(|h| std::str::from_utf8(h).ok());
                            let Some(code) = hex.and_then(|h| u32::from_str_radix(h, 16).ok())
                            else {
                                return self.err("a malformed \\u escape");
                            };
                            self.at += 4;
                            // A surrogate stands for no character of its own:
                            // the layout's names and digests have none.
                            char::from_u32(code).unwrap_or('\u{fffd}')
                        }
                        _ => return self.err("a malformed escape"),
                    };
                    let mut buf = [0; 4];
                    out.extend_from_slice(unescaped.encode_utf8(&mut buf).as_bytes());
                }
                Some(&c) if c < 0x20 => return self.err("a control character in a string"),
                Some(&c) => {
                    out.push(c);
                    self.at += 1;
                }
            }
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    #[test]
    fn json_is_parsed() {
        let v = parse(br#" {"a": [1, -2.5e1, true, null], "b": "x\"\u00e9\n", "c": {}} "#).unwrap();
        assert_eq!(v.get("b").and_then(Json::string), Some("x\"\u{e9}\n"));
        assert_eq!(v.get("a").and_then(Json::array).map(<[Json]>::len), Some(4));
        for bad in [
            &b"{"[..],
            b"[1,]",
            b"{\"a\" 1}",
            b"\"\x01\"",
            b"1 2",
            b"{\"a\":1,\"a\":2}",
        ] {
            assert!(parse(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
    }

    /// A tar file of `files`, as ustar writes one.
    pub fn tar(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, data) in files {
            let mut h = [0u8; 512];
            h[..name.len()].copy_from_slice(name.as_bytes());
            h[100..107].copy_from_slice(b"0000444");
            h[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
            h[156] = b'0';
            h[257..263].copy_from_slice(b"ustar\0");
            out.extend_from_slice(&h);
            out.extend_from_slice(data);
            out.resize(out.len().div_ceil(512) * 512, 0);
        }
        out.resize(out.len() + 1024, 0);
        out
    }

    /// A layout as `docker save --platform linux/<arch>` writes one, of an
    /// image for `os`/`arch`, with `descriptors` copies of its descriptor in
    /// index.json, and the digest of its manifest.
    pub fn layout(os: &str, arch: &str, descriptors: usize) -> (Vec<u8>, String) {
        let config =
            format!(r#"{{"architecture":"{arch}","os":"{os}","config":{{"User":"65532:65532"}}}}"#);
        let (c, m) = ("c".repeat(64), "a".repeat(64));
        let manifest = format!(
            r#"{{"schemaVersion":2,"mediaType":"{MANIFEST}","config":{{"mediaType":"application/vnd.oci.image.config.v1+json","digest":"sha256:{c}","size":{}}},"layers":[]}}"#,
            config.len()
        );
        let descriptor = format!(
            r#"{{"mediaType":"{MANIFEST}","digest":"sha256:{m}","size":{}}}"#,
            manifest.len()
        );
        let index = format!(
            r#"{{"schemaVersion":2,"manifests":[{}]}}"#,
            vec![descriptor; descriptors].join(",")
        );
        let files = [
            ("blobs/sha256/".to_owned() + &c, config.into_bytes()),
            ("blobs/sha256/".to_owned() + &m, manifest.into_bytes()),
            ("index.json".into(), index.into_bytes()),
            ("manifest.json".into(), b"[]".to_vec()),
            (
                "oci-layout".into(),
                br#"{"imageLayoutVersion":"1.0.0"}"#.to_vec(),
            ),
        ];
        let files: Vec<(&str, &[u8])> = files.iter().map(|(n, d)| (n.as_str(), &d[..])).collect();
        (tar(&files), format!("sha256:{m}"))
    }

    #[test]
    fn the_digest_of_one_image_of_its_platform() {
        let (archive, digest) = layout("linux", "amd64", 1);
        assert_eq!(image_digest(&archive, "amd64"), Ok(digest));
        assert_eq!(
            image_digest(&archive, "arm64"),
            Err("its image is for linux/amd64".into())
        );
        let (two, _) = layout("linux", "amd64", 2);
        assert_eq!(
            image_digest(&two, "amd64"),
            Err("its index.json names 2 descriptors, not one".into())
        );
        let (_, digest) = layout("linux", "amd64", 1);
        let index = format!(
            r#"{{"manifests":[{{"mediaType":"application/vnd.oci.image.index.v1+json","digest":"{digest}"}}]}}"#
        );
        let nested = tar(&[("oci-layout", b"{}"), ("index.json", index.as_bytes())]);
        let err = image_digest(&nested, "amd64").unwrap_err();
        assert!(
            err.contains("not an image manifest: save one platform's image"),
            "{err}"
        );
        assert!(image_digest(b"not a tar", "amd64").is_err());
        assert_eq!(
            image_digest(&tar(&[("index.json", b"{}")]), "amd64"),
            Err("it has no oci-layout".into())
        );
    }
}
