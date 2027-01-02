use super::{
    MAX_NAME, Reserved, artifact_name, capture_name, context_fetch_path, exit_code, percent_decode,
    request_path, reserved, unreadable_exit_code,
};

#[test]
fn reserved_names_match_every_spelling() {
    for host in [
        "artifacts",
        "ARTIFACTS",
        "Artifacts.",
        "artifacts:80",
        "artifacts.:443",
    ] {
        assert_eq!(reserved(host), Some(Reserved::Artifacts), "{host}");
    }
    for host in ["cwd", "CWD", "cwd.", "Cwd:8080"] {
        assert_eq!(reserved(host), Some(Reserved::Cwd), "{host}");
    }
    for host in [
        "artifacts..",
        "artifacts.example",
        "cwdx",
        "",
        "[::1]:80",
        "example.com",
    ] {
        assert_eq!(reserved(host), None, "{host}");
    }
}

#[test]
fn decodes_paths() {
    assert_eq!(request_path("/%68eartbeat").unwrap(), b"/heartbeat");
    assert_eq!(request_path("/a%2Fb?x=1").unwrap(), b"/a/b");
    assert_eq!(request_path("/%2e%2e/x").unwrap(), b"/../x");
    assert_eq!(percent_decode("%"), None);
    assert_eq!(percent_decode("%4"), None);
    assert_eq!(percent_decode("%zz"), None);
}

#[test]
fn names_artifacts() {
    assert_eq!(artifact_name(b"/").as_deref(), Some("unnamed"));
    assert_eq!(artifact_name(b"").as_deref(), Some("unnamed"));
    assert_eq!(artifact_name(b"/a/b.tar.gz").as_deref(), Some("a/b.tar.gz"));
    let longest = "a".repeat(MAX_NAME);
    assert_eq!(
        artifact_name(format!("/{longest}").as_bytes()),
        Some(longest.clone())
    );
    for bad in [
        &b"//a"[..],
        b"/a/",
        b"/a//b",
        b"/.a",
        b"/a.",
        b"/-a",
        b"/a_",
        b"/a/../b",
        b"/a b",
        b"/a%",
        b"/\xc3\xa9",
    ] {
        assert_eq!(
            artifact_name(bad),
            None,
            "{:?}",
            String::from_utf8_lossy(bad)
        );
    }
    assert_eq!(artifact_name(format!("/{longest}a").as_bytes()), None);
}

#[test]
fn fetches_context_paths() {
    for (path, want) in [
        (&b"/"[..], "/v1/context/"),
        (b"//", "/v1/context/"),
        (b"", "/v1/context/"),
        (b"/a", "/v1/context/a"),
        (b"/a/", "/v1/context/a/"),
        (b"/.config/-x_1", "/v1/context/.config/-x_1"),
        (b"/a/b/c.txt", "/v1/context/a/b/c.txt"),
    ] {
        assert_eq!(
            context_fetch_path(path).as_deref(),
            Some(want),
            "{:?}",
            String::from_utf8_lossy(path)
        );
    }
    for bad in [
        &b"///"[..],
        b"/a//b",
        b"/./a",
        b"/a/..",
        b"/..",
        b"/a b",
        b"/a?",
        b"/a//",
        // A segment may start with `.`, `-` or `_`, but not end with one.
        b"/a.",
        b"/a-",
        b"/a_",
        b"/dir/x_/",
        b"/.warden./x",
    ] {
        assert_eq!(
            context_fetch_path(bad),
            None,
            "{:?}",
            String::from_utf8_lossy(bad)
        );
    }
}

#[test]
fn reads_exit_codes() {
    for (query, want) in [
        (None, 0),
        (Some(""), 0),
        (Some("code="), 0),
        (Some("code"), 0),
        (Some("code=0"), 0),
        (Some("code=7"), 7),
        (Some("code=-1"), -1),
        (Some("x=1&code=%32"), 2),
        (Some("code=9223372036854775807"), i64::MAX),
        (Some("code=-9223372036854775808"), i64::MIN),
    ] {
        assert_eq!(exit_code(query), Ok(want), "{query:?}");
    }
    for (query, value) in [
        ("code=7x", "7x"),
        ("code=+5", " 5"),
        ("code=%2B5", "+5"),
        ("code=-", "-"),
        ("code=1.0", "1.0"),
        ("code=9223372036854775808", "9223372036854775808"),
        ("code=abc", "abc"),
    ] {
        assert_eq!(exit_code(Some(query)), Err(value.into()), "{query}");
    }
    assert!(exit_code(Some("code=1&code=2")).is_err());
    assert!(exit_code(Some("code=%zz")).is_err());
    assert_eq!(
        unreadable_exit_code("7x"),
        "exit code \"7x\" could not be read"
    );
}

#[test]
fn names_captures_in_go_shape() {
    assert_eq!(
        capture_name(1, "GET", "example.com:8080", "/a/b", "req.headers"),
        "001-GET-example.com-8080-a-b.req.headers"
    );
    assert_eq!(capture_name(1234, "GET", "h", "/", ""), "1234-GET-h");
    assert_eq!(
        capture_name(2, "GET", "h", &format!("/{}", "p".repeat(100)), "s"),
        format!("002-GET-h-{}.s", "p".repeat(80))
    );
    assert_eq!(
        capture_name(3, "GET", "h\u{e9}/x", "/a?b", "s"),
        "003-GET-h___x-a_b.s"
    );
}

#[test]
fn bounds_capture_names() {
    let long_host = "h".repeat(400);
    let name = capture_name(1, "GET", &long_host, "/path", "resp.body");
    assert_eq!(name.len(), MAX_NAME);
    assert!(
        name.starts_with("001-GET-hhh") && name.ends_with(".resp.body"),
        "{name}"
    );
    let host = "h".repeat(200);
    let name = capture_name(
        1,
        "GET",
        &host,
        "/abcdefghijklmnopqrstuvwxyz0123456789",
        "resp.body",
    );
    assert_eq!(name.len(), MAX_NAME);
    assert!(name.contains(&format!("{host}-abc")), "{name}");
    let name = capture_name(1, &"M".repeat(300), "h", "/p", "s");
    assert_eq!(name.len(), MAX_NAME);
    for name in [name, capture_name(0, ".", ".", "/.", ".")] {
        assert!(
            name.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        );
        assert!(name.bytes().any(|b| b != b'.'));
    }
}
