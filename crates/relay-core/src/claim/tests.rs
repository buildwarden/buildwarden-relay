use std::net::Ipv4Addr;

use super::{Capture, Collector, CollectorUrl, Mode, Refusal, Trailing, read};

/// The example certificate of relay-claim v1, a P-256 CA.
const CERT: &str = "-----BEGIN CERTIFICATE-----\nMIIBjjCCATWgAwIBAgIUG4o2Egckf+B8+6ugLVQqgnmcaJgwCgYIKoZIzj0EAwIw\nFTETMBEGA1UEAwwKRXhhbXBsZSBDQTAeFw0yNjExMTYwMTA0NDFaFw0zNjExMTMw\nMTA0NDFaMBUxEzARBgNVBAMMCkV4YW1wbGUgQ0EwWTATBgcqhkjOPQIBBggqhkjO\nPQMBBwNCAAQkJfpFUs3784e31/KBAQUvVxIXGaXUyJxUkAWPdCdbarlVHQzWOvbK\nYwHNce9QxMU1cAqGpRCq9yhyZlW27FrDo2MwYTAdBgNVHQ4EFgQUaIivMBJKp2cy\nrHtxGRCevQofHKMwHwYDVR0jBBgwFoAUaIivMBJKp2cyrHtxGRCevQofHKMwDwYD\nVR0TAQH/BAUwAwEB/zAOBgNVHQ8BAf8EBAMCAQYwCgYIKoZIzj0EAwIDRwAwRAIg\nPIcJJJwJcyTF4pHQ3bCfkzqSJCBf3FSJYhYeB+Ox9xYCIEkv4ul6picQXPMbJd4G\nJkKEsS/7iOYjhiKZAipBlpRd\n-----END CERTIFICATE-----\n";

fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A valid claim's members, as JSON text, which a test edits.
fn base() -> Vec<(&'static str, String)> {
    vec![
        ("collector_url", quote("http://collector.tunnel")),
        ("upstream_ca_certs", format!("[{}]", quote(CERT))),
        ("upstream_dns", r#"["192.0.2.53"]"#.into()),
    ]
}

fn body(members: &[(&str, String)]) -> Vec<u8> {
    let inner: Vec<String> = members
        .iter()
        .map(|(n, v)| format!("{}:{v}", quote(n)))
        .collect();
    format!("{{{}}}", inner.join(",")).into_bytes()
}

fn with(name: &'static str, value: &str) -> Vec<u8> {
    let mut m = base();
    m.retain(|(n, _)| *n != name);
    m.push((name, value.into()));
    body(&m)
}

fn without(name: &str) -> Vec<u8> {
    let mut m = base();
    m.retain(|(n, _)| *n != name);
    body(&m)
}

fn refusal(body: &[u8]) -> Refusal {
    read(body, Mode::Vm, true).unwrap_err()
}

fn invalid(body: &[u8], want: &str) {
    let r = refusal(body);
    assert_eq!(r.status(), 400);
    let text = r.to_string();
    assert!(
        text.starts_with("invalid claim: ") && text.contains(want),
        "{text:?} lacks {want:?}"
    );
}

fn b64(bytes: &[u8]) -> String {
    const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |a, (i, &b)| a | (u32::from(b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ABC[(n >> (18 - 6 * i)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn environment(payload: &[u8], metadata: &[u8], kind: Option<&str>) -> String {
    let kind = kind.map_or(String::new(), |k| format!("\"type\":{},", quote(k)));
    format!(
        "{{{kind}\"payload\":\"{}\",\"metadata\":\"{}\"}}",
        b64(payload),
        b64(metadata)
    )
}

#[test]
fn reads_a_valid_claim() {
    let mut m = base();
    m.push(("collector_token", quote("tok")));
    m.push(("capture_mode", quote("all")));
    m.push((
        "build_link",
        r#"{"prefix":"192.0.2.0/30","relay":"192.0.2.1","guest":"192.0.2.2"}"#.into(),
    ));
    m.push(("upstream_dns", r#"["198.51.100.53","203.0.113.53"]"#.into()));
    m.retain(|(n, v)| *n != "upstream_dns" || v.contains("198"));
    m.push(("build_timeout_seconds", "7200".into()));
    m.push((
        "environment",
        environment(
            br#"{"type":"conformance-test/v1"}"#,
            &[0xa0],
            Some("conformance-test/v1"),
        ),
    ));
    let claim = read(&body(&m), Mode::Vm, true).unwrap();
    assert_eq!(claim.collector, Collector::Tunnel);
    assert_eq!(claim.collector_token.as_deref(), Some("tok"));
    assert_eq!(claim.capture, Capture::All);
    assert_eq!(claim.upstream_roots.as_ref().map(Vec::len), Some(1));
    assert_eq!(
        claim.upstream_dns,
        [
            Ipv4Addr::new(198, 51, 100, 53),
            Ipv4Addr::new(203, 0, 113, 53)
        ]
    );
    assert_eq!(claim.build_timeout_seconds, Some(7200));
    let link = claim.build_link.unwrap();
    assert_eq!((link.len, link.guest), (30, Ipv4Addr::new(192, 0, 2, 2)));
    assert_eq!(claim.environment.unwrap().kind, "conformance-test/v1");
}

#[test]
fn reads_null_roots_as_no_upstream_tls() {
    let claim = read(&with("upstream_ca_certs", "null"), Mode::Container, true).unwrap();
    assert_eq!(claim.upstream_roots, None);
}

#[test]
fn refuses_what_does_not_decode_strictly() {
    for (b, want) in [
        (&b""[..], "not JSON"),
        (b"[]", "not a JSON object"),
        (b"\"x\"", "not a JSON object"),
        (b"collector_url=x", "not JSON"),
    ] {
        invalid(b, want);
    }
    let mut trailing = body(&base());
    trailing.extend_from_slice(b" {}");
    invalid(&trailing, "data after");
    let mut twice = base();
    twice.push(("collector_url", quote("http://collector.tunnel")));
    invalid(&body(&twice), "\"collector_url\" appears twice");
    invalid(
        &with("COLLECTOR_URL", "\"x\""),
        "unknown field \"COLLECTOR_URL\"",
    );
    invalid(
        &with("collector_urls", "\"x\""),
        "unknown field \"collector_urls\"",
    );
    invalid(
        &with("collector_token", "null"),
        "the member \"collector_token\" is null",
    );
    invalid(&with("collector_url", "7"), "collector_url: a number");
    invalid(
        &with("upstream_dns", "\"192.0.2.53\""),
        "upstream_dns: a string",
    );
    invalid(&with("environment", "[\"e30=\"]"), "environment: an array");
    invalid(
        &with("environment", r#"{"payload":"e30*","metadata":"oA=="}"#),
        "environment: payload is not standard base64",
    );
    invalid(
        &with("environment", r#"{"payload":7,"metadata":"oA=="}"#),
        "environment: payload: a number",
    );
    invalid(
        &with(
            "environment",
            r#"{"payload":"e30=","metadata":"oA==","kind":"x"}"#,
        ),
        "environment: unknown field \"kind\"",
    );
    invalid(
        &with("environment", r#"{"payload":null,"metadata":"oA=="}"#),
        "environment: the member \"payload\" is null",
    );
    invalid(
        &with(
            "build_link",
            r#"{"prefix":10,"relay":"10.100.0.1","guest":"10.100.0.2"}"#,
        ),
        "build_link: prefix: a number",
    );
    invalid(
        &with(
            "build_link",
            r#"{"prefix":"10.100.0.0/30","relay":"10.100.0.1","guest":"10.100.0.2","gateway":"x"}"#,
        ),
        "build_link: unknown field \"gateway\"",
    );
    let mut big = b"{\"collector_url\":\"".to_vec();
    big.resize(super::MAX_BODY + 1, b'a');
    invalid(&big, "over 16 MiB");
}

#[test]
fn refuses_a_missing_or_unopened_collector() {
    invalid(&without("collector_url"), "collector_url is required");
    invalid(&with("collector_url", "\"\""), "collector_url is required");
    let r = read(&body(&base()), Mode::Vm, false).unwrap_err();
    assert_eq!(
        r.to_string(),
        "invalid claim: collector_url selects the tunnel, but none is open"
    );
}

#[test]
fn reads_capture_modes() {
    for (mode, want) in [
        ("\"\"", Capture::Nothing),
        ("\"none\"", Capture::Nothing),
        ("\"headers\"", Capture::Headers),
        ("\"bodies\"", Capture::Bodies),
    ] {
        let claim = read(&with("capture_mode", mode), Mode::Vm, true).unwrap();
        assert_eq!(claim.capture, want);
    }
    assert_eq!(
        read(&body(&base()), Mode::Vm, true).unwrap().capture,
        Capture::Nothing
    );
    invalid(
        &with("capture_mode", "\"Headers\""),
        "capture_mode: \"Headers\"",
    );
}

#[test]
fn refuses_unusable_roots() {
    invalid(
        &without("upstream_ca_certs"),
        "upstream_ca_certs is required",
    );
    invalid(
        &with("upstream_ca_certs", "[]"),
        "upstream_ca_certs: the list is empty",
    );
    invalid(
        &with("upstream_ca_certs", "[\"not a certificate\"]"),
        "upstream_ca_certs[0] holds no PEM certificate",
    );
    invalid(
        &with("upstream_ca_certs", &quote(CERT)),
        "upstream_ca_certs: a string",
    );
    invalid(
        &with("upstream_ca_certs", "[7]"),
        "upstream_ca_certs[0]: a number",
    );
    let bad = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
    invalid(
        &with(
            "upstream_ca_certs",
            &format!("[{},{}]", quote(CERT), quote(bad)),
        ),
        "upstream_ca_certs[1]: a CERTIFICATE block is not a DER certificate",
    );
    // One DER sequence, but no certificate rustls can use as a root.
    let empty = "-----BEGIN CERTIFICATE-----\nMAA=\n-----END CERTIFICATE-----\n";
    invalid(
        &with(
            "upstream_ca_certs",
            &format!("[{},{}]", quote(CERT), quote(empty)),
        ),
        "upstream_ca_certs[1]: ",
    );
    let open = "-----BEGIN CERTIFICATE-----\nMAA=\n";
    invalid(
        &with("upstream_ca_certs", &format!("[{}]", quote(open))),
        "upstream_ca_certs[0]: a CERTIFICATE block has no end line",
    );
    let key_only = "-----BEGIN PRIVATE KEY-----\nMAA=\n-----END PRIVATE KEY-----\n";
    invalid(
        &with("upstream_ca_certs", &format!("[{}]", quote(key_only))),
        "upstream_ca_certs[0] holds no PEM certificate",
    );
    // Explanatory text and other blocks around a certificate are allowed,
    // and a bundle may hold several.
    let bundle = format!("a root\n{key_only}{CERT}{CERT}");
    let claim = read(
        &with("upstream_ca_certs", &format!("[{}]", quote(&bundle))),
        Mode::Vm,
        true,
    )
    .unwrap();
    assert_eq!(claim.upstream_roots.map(|r| r.len()), Some(2));
}

#[test]
fn refuses_build_links_that_break_a_rule() {
    for (prefix, relay, guest) in [
        ("fd00::/126", "fd00::1", "fd00::2"),
        ("10.100.0.0/30", "fd00::1", "10.100.0.2"),
        ("ten/30", "10.100.0.1", "10.100.0.2"),
        ("10.100.0.0", "10.100.0.1", "10.100.0.2"),
        ("10.100.0.0/030", "10.100.0.1", "10.100.0.2"),
        ("10.0.0.0/08", "10.0.0.1", "10.0.0.2"),
        ("10.100.0.1/30", "10.100.0.1", "10.100.0.2"),
        ("10.100.0.0/31", "10.100.0.0", "10.100.0.1"),
        ("10.0.0.0/7", "10.0.0.1", "10.0.0.2"),
        ("10.100.0.0/30", "10.100.0.5", "10.100.0.2"),
        ("10.100.0.0/30", "10.100.0.1", "10.100.1.2"),
        ("10.100.0.0/29", "10.100.0.0", "10.100.0.2"),
        ("10.100.0.0/29", "10.100.0.1", "10.100.0.7"),
        ("10.100.0.0/29", "10.100.0.1", "10.100.0.1"),
        ("0.100.0.0/30", "0.100.0.1", "0.100.0.2"),
        ("127.100.0.0/30", "127.100.0.1", "127.100.0.2"),
        ("169.254.100.0/30", "169.254.100.1", "169.254.100.2"),
        ("224.100.0.0/30", "224.100.0.1", "224.100.0.2"),
        ("240.100.0.0/30", "240.100.0.1", "240.100.0.2"),
    ] {
        let link = format!(r#"{{"prefix":"{prefix}","relay":"{relay}","guest":"{guest}"}}"#);
        invalid(&with("build_link", &link), "build_link: ");
    }
    for missing in ["prefix", "relay", "guest"] {
        let mut members = vec![
            ("prefix", "10.100.0.0/30"),
            ("relay", "10.100.0.1"),
            ("guest", "10.100.0.2"),
        ];
        members.retain(|(n, _)| *n != missing);
        let link: Vec<String> = members
            .iter()
            .map(|(n, v)| format!("\"{n}\":\"{v}\""))
            .collect();
        invalid(
            &with("build_link", &format!("{{{}}}", link.join(","))),
            &format!("build_link: {missing} is required"),
        );
    }
}

#[test]
fn refuses_upstream_dns_that_breaks_a_rule() {
    for list in [
        "[]",
        r#"["2001:db8::53"]"#,
        r#"["192.0.2.53:53"]"#,
        r#"["resolver.example"]"#,
        r#"["0.0.0.0"]"#,
        r#"["224.0.0.251"]"#,
        r#"["255.255.255.255"]"#,
        r#"["192.0.2.53","2001:db8::53"]"#,
        r#"["192.0.2.053"]"#,
    ] {
        invalid(&with("upstream_dns", list), "upstream_dns: ");
    }
    let mut m = base();
    m.retain(|(n, _)| *n != "upstream_dns");
    m.push((
        "build_link",
        r#"{"prefix":"10.100.0.0/29","relay":"10.100.0.1","guest":"10.100.0.2"}"#.into(),
    ));
    m.push(("upstream_dns", r#"["192.0.2.53","10.100.0.2"]"#.into()));
    invalid(
        &body(&m),
        "upstream_dns: [1] 10.100.0.2 is inside the build_link",
    );
}

/// CLAIM-56: every entry lies wholly inside a private or link-local network
/// or is the metadata address outside them, and none inside the build link.
#[test]
fn reads_upstream_allow_and_refuses_an_entry_that_breaks_a_rule() {
    for (entry, why) in [
        ("mirror.example", "is not an IPv4 address or network"),
        ("10.20.0.80:443", "is not an IPv4 address or network"),
        ("fd00::1", "is not an IPv4 address or network"),
        ("::ffff:10.20.0.80", "is not an IPv4 address or network"),
        ("10.20.0.0/33", "is not an IPv4 address or network"),
        ("10.20.0.0/", "is not an IPv4 address or network"),
        ("10.0.0.0/08", "is not an IPv4 address or network"),
        ("10.20.0.1/24", "is not its own network address"),
        ("203.0.113.1", "is not a private or link-local address"),
        ("0.0.0.0/0", "is not a private or link-local address"),
        ("10.0.0.0/7", "is not a private or link-local address"),
        ("172.0.0.0/11", "is not a private or link-local address"),
        ("192.168.0.0/15", "is not a private or link-local address"),
        ("169.254.0.0/15", "is not a private or link-local address"),
        ("100.100.100.0/24", "is not a private or link-local address"),
        ("127.0.0.1", "is not a private or link-local address"),
        ("0.0.0.0", "is not a private or link-local address"),
        ("224.0.0.251", "is not a private or link-local address"),
    ] {
        invalid(
            &with("upstream_allow", &format!(r#"["10.20.0.80","{entry}"]"#)),
            &format!(r#"upstream_allow: [1] "{entry}" {why}"#),
        );
    }
    invalid(&with("upstream_allow", "[]"), "upstream_allow: the list is");
    invalid(
        &with("upstream_allow", r#""10.20.0.80""#),
        "upstream_allow: a string where a list is required",
    );
    invalid(
        &with("upstream_allow", "[7]"),
        "upstream_allow: [0]: a number where a string is required",
    );

    let linked = |list: &str| {
        let mut m = base();
        m.push((
            "build_link",
            r#"{"prefix":"10.100.0.0/29","relay":"10.100.0.1","guest":"10.100.0.2"}"#.into(),
        ));
        m.push(("upstream_allow", list.into()));
        body(&m)
    };
    for inside in ["10.100.0.2", "10.100.0.0/29", "10.100.0.4/30"] {
        invalid(
            &linked(&format!(r#"["{inside}"]"#)),
            &format!(r#"upstream_allow: [0] "{inside}" is inside the build_link"#),
        );
    }
    // An entry that contains the build link is taken: the link stays refused
    // where the relay dials (Egress).
    let claim = read(
        &linked(r#"["10.0.0.0/8","192.168.7.0/24","169.254.169.254","100.100.100.200/32"]"#),
        Mode::Vm,
        true,
    )
    .unwrap();
    assert_eq!(
        claim.upstream_allow,
        [
            (Ipv4Addr::new(10, 0, 0, 0), 8),
            (Ipv4Addr::new(192, 168, 7, 0), 24),
            (Ipv4Addr::new(169, 254, 169, 254), 32),
            (Ipv4Addr::new(100, 100, 100, 200), 32),
        ]
    );
    let none = read(&body(&base()), Mode::Vm, true).unwrap();
    assert_eq!(none.upstream_allow, []);
}

#[test]
fn refuses_a_build_timeout_that_is_not_a_positive_integer() {
    for value in ["0", "-1", "1.5", "1e3", "\"60\"", "18446744073709551616"] {
        invalid(
            &with("build_timeout_seconds", value),
            "build_timeout_seconds: ",
        );
    }
    let claim = read(&with("build_timeout_seconds", "1"), Mode::Vm, true).unwrap();
    assert_eq!(claim.build_timeout_seconds, Some(1));
}

#[test]
fn reads_the_trailing_download_timeout_and_refuses_any_other_value() {
    let field = "trailing_download_timeout_seconds";
    let absent = read(&body(&base()), Mode::Vm, true).unwrap();
    assert_eq!(absent.trailing_download_timeout, Trailing::None);
    for (value, want) in [
        ("0", Trailing::None),
        ("30", Trailing::Seconds(30)),
        ("-1", Trailing::Unlimited),
        (
            "9223372036854775807",
            Trailing::Seconds(9_223_372_036_854_775_807),
        ),
    ] {
        let claim = read(&with(field, value), Mode::Vm, true).unwrap();
        assert_eq!(claim.trailing_download_timeout, want, "{value}");
    }
    for value in [
        "-2",
        "-0",
        "1.5",
        "1e3",
        "\"30\"",
        "true",
        "[30]",
        "9223372036854775808",
    ] {
        assert_eq!(
            read(&with(field, value), Mode::Vm, true)
                .unwrap_err()
                .to_string(),
            "invalid claim: trailing_download_timeout_seconds is not -1, 0 or a positive integer of seconds",
            "{value}"
        );
    }
}

#[test]
fn refuses_what_the_mode_cannot_apply() {
    let r = refusal(&without("upstream_dns"));
    assert_eq!(
        r.to_string(),
        "claim refused: upstream_dns is absent and the relay has no resolver configuration"
    );
    assert_eq!(r.status(), 400);
    let link = with(
        "build_link",
        r#"{"prefix":"10.100.0.0/30","relay":"10.100.0.1","guest":"10.100.0.2"}"#,
    );
    assert!(read(&link, Mode::Vm, true).is_ok());
    assert_eq!(
        read(&link, Mode::Container, true).unwrap_err().to_string(),
        "claim refused: build_link: container mode does not take one"
    );
    assert!(read(&link, Mode::Host, true).is_ok());
    // A container-mode relay refuses no address, so an exception would have
    // no effect there; a broken one is invalid in that mode too.
    assert_eq!(
        read(
            &with("upstream_allow", r#"["10.20.0.80"]"#),
            Mode::Container,
            true
        )
        .unwrap_err()
        .to_string(),
        "claim refused: upstream_allow: container mode does not take one"
    );
    assert!(
        read(
            &with("upstream_allow", r#"["8.8.8.8"]"#),
            Mode::Container,
            true
        )
        .unwrap_err()
        .to_string()
        .starts_with("invalid claim: upstream_allow: ")
    );
}

#[test]
fn host_mode_refuses_a_claim_without_a_build_link() {
    let refused = read(&body(&base()), Mode::Host, true).unwrap_err();
    assert_eq!(refused.status(), 400);
    assert_eq!(
        refused.to_string(),
        "claim refused: build_link: host mode needs one"
    );
}

#[test]
fn an_invalid_claim_is_refused_before_one_the_mode_cannot_apply() {
    let mut m = base();
    m.retain(|(n, _)| *n != "upstream_dns");
    m.push(("capture_mode", quote("x")));
    assert_eq!(refusal(&body(&m)).status(), 400);
    assert!(
        refusal(&body(&m))
            .to_string()
            .starts_with("invalid claim: ")
    );
}

fn start_failed(b: &[u8], want: &str) {
    let r = refusal(b);
    assert_eq!(r.status(), 500, "{r}");
    let text = r.to_string();
    assert!(
        text.starts_with("relay start failed: ") && text.contains(want),
        "{text:?} lacks {want:?}"
    );
}

#[test]
fn an_unusable_environment_fails_the_start() {
    let t = br#"{"type":"conformance-test/v1"}"#;
    let big = format!(r#"{{"type":"t/v1","pad":"{}"}}"#, "a".repeat(1 << 20));
    for (env, want) in [
        (environment(b"", &[0xa0], None), "the payload is empty"),
        (r#"{"metadata":"oA=="}"#.to_owned(), "the payload is empty"),
        (
            environment(big.as_bytes(), &[0xa0], None),
            "the payload is over 1 MiB",
        ),
        (
            environment(br#"["t/v1"]"#, &[0xa0], None),
            "not a JSON object",
        ),
        (environment(br#"{"n":1}"#, &[0xa0], None), "names no type"),
        (
            environment(br#"{"type":""}"#, &[0xa0], None),
            "not a non-empty string",
        ),
        (environment(t, &[0xa0], Some("other/v1")), "differs"),
        (environment(t, &[0x80], None), "metadata: not a CBOR map"),
        (environment(t, &[0xa1, 0x01, 0x01], None), "metadata: a key"),
        (environment(t, &[0xa0, 0x00], None), "metadata: bytes after"),
        (
            environment(t, &[0xf6], None),
            "metadata: not a CBOR map but null",
        ),
        (environment(t, &[], None), "metadata: not well-formed"),
    ] {
        start_failed(&with("environment", &env), "environment: ");
        start_failed(&with("environment", &env), want);
    }
}

#[test]
fn reads_an_oci_image_payload() {
    for payload in [
        &br#"{"schemaVersion":2,"layers":[]}"#[..],
        br#"{"schemaVersion":2,"manifests":[]}"#,
        br#"{"schemaVersion":2,"mediaType":"application/vnd.oci.image.index.v1+json"}"#,
    ] {
        let claim = read(
            &with("environment", &environment(payload, &[0xa0], None)),
            Mode::Vm,
            true,
        )
        .unwrap();
        assert_eq!(claim.environment.unwrap().kind, "oci-image/v1");
    }
    // An empty type is the payload's.
    let env = environment(br#"{"type":"t/v1"}"#, &[0xa0], Some(""));
    assert!(read(&with("environment", &env), Mode::Vm, true).is_ok());
}

#[test]
fn an_unusable_environment_is_found_after_the_400s() {
    let mut m = base();
    m.retain(|(n, _)| *n != "upstream_dns");
    m.push(("environment", environment(b"", &[0xa0], None)));
    assert_eq!(refusal(&body(&m)).status(), 400);
}

#[test]
fn reads_collector_urls() {
    for (url, host, port, path) in [
        ("http://collector.example", "collector.example", 80, ""),
        (
            "http://Collector.Example:8080/",
            "collector.example",
            8080,
            "",
        ),
        ("http://192.0.2.1:9/base//", "192.0.2.1", 9, "/base"),
        (
            "http://[2001:db8::1]:8080/a/b",
            "[2001:db8::1]",
            8080,
            "/a/b",
        ),
        ("http://collector.tunnel/", "collector.tunnel", 80, ""),
    ] {
        let claim = read(&with("collector_url", &quote(url)), Mode::Vm, true).unwrap();
        assert_eq!(
            claim.collector,
            Collector::Url(CollectorUrl {
                host: host.into(),
                port,
                base_path: path.into()
            }),
            "{url}"
        );
    }
    start_failed(
        &with("collector_url", "\"https://collector.example\""),
        "collector_url: https needs roots this relay does not have",
    );
    for url in [
        "ftp://x",
        "collector.example",
        "http://",
        "http://user@host",
        "http://host:0",
        "http://host:65536",
        "http://host:",
        "http://host?q",
        "http://host#f",
        "http://ho st",
        "http://[::1",
        "http://[nope]",
    ] {
        start_failed(&with("collector_url", &quote(url)), "collector_url: ");
    }
}
