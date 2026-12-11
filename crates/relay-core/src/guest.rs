//! The pure parts of the guest API (`relay-guest-api`): which reserved host
//! a request is for (GUEST-17, N23), its path percent-decoded, an artifact's
//! name (GUEST-27, GUEST-28), a context path and the collector path it is
//! fetched at (GUEST-33, GUEST-34, COLLIN-12; N12), the exit code (GUEST-22;
//! N21) and a capture's name (COLLOUT-16; N15).

use std::fmt::Write as _;

/// The longest artifact name, context path or capture name, in bytes.
pub const MAX_NAME: usize = 255;

/// A reserved host of the build link (GUEST-17).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reserved {
    /// `artifacts`: the build's outputs and the relay's own endpoints.
    Artifacts,
    /// `cwd`: the build context.
    Cwd,
}

/// The reserved host `host` names, if any: `artifacts` or `cwd`, compared
/// without regard to ASCII case, with a port and one trailing dot ignored
/// (N23), so that no spelling of a reserved name is proxied upstream.
#[must_use]
pub fn reserved(host: &str) -> Option<Reserved> {
    let name = if host.starts_with('[') {
        host
    } else {
        host.rsplit_once(':').map_or(host, |(name, _)| name)
    };
    let name = name.strip_suffix('.').unwrap_or(name);
    if name.eq_ignore_ascii_case("artifacts") {
        Some(Reserved::Artifacts)
    } else if name.eq_ignore_ascii_case("cwd") {
        Some(Reserved::Cwd)
    } else {
        None
    }
}

fn hex(byte: u8) -> Option<u8> {
    char::from(byte)
        .to_digit(16)
        .and_then(|d| u8::try_from(d).ok())
}

/// `text` percent-decoded (RFC 3986, section 2.1); `None` when a `%` is not
/// followed by two hexadecimal digits.
#[must_use]
pub fn percent_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let high = hex(*bytes.get(i + 1)?)?;
            let low = hex(*bytes.get(i + 2)?)?;
            out.push(high << 4 | low);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(out)
}

/// The path of a request target for a reserved host, without its query,
/// percent-decoded; `None` when it cannot be decoded.
#[must_use]
pub fn request_path(target_path: &str) -> Option<Vec<u8>> {
    let path = target_path.split_once('?').map_or(target_path, |(p, _)| p);
    percent_decode(path)
}

fn segment_ok(segment: &[u8], context: bool) -> bool {
    let (Some(&first), Some(&last)) = (segment.first(), segment.last()) else {
        return false;
    };
    let edge = |b: u8| matches!(b, b'.' | b'-' | b'_');
    segment
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || edge(b))
        // A context path's segment may also start with `.`, `-` or `_`
        // (GUEST-33), so that `.` and `..` are refused by their end.
        && !edge(last)
        && (context || !edge(first))
}

fn name_ok(name: &[u8], context: bool) -> bool {
    name.len() <= MAX_NAME && name.split(|&b| b == b'/').all(|s| segment_ok(s, context))
}

/// The artifact name of a `POST` to `artifacts` whose decoded path is
/// `path` (GUEST-27, GUEST-28): the path without its leading `/`, `unnamed`
/// when that is empty; `None` when the name breaks GUEST-28's rule.
#[must_use]
pub fn artifact_name(path: &[u8]) -> Option<String> {
    let name = path.strip_prefix(b"/").unwrap_or(path);
    if name.is_empty() {
        return Some("unnamed".into());
    }
    if !name_ok(name, false) {
        return None;
    }
    String::from_utf8(name.to_vec()).ok()
}

/// The collector path (`collector-inputs`) a `GET` for `cwd` whose decoded
/// path is `path` is fetched at (GUEST-33, GUEST-34): one leading and one
/// trailing `/` removed, each segment percent-encoded, a trailing `/` kept,
/// so that `/` and `//` both fetch the root, `/v1/context/` (N12). `None`
/// when the context path breaks GUEST-33's rule: the relay answers `403`.
#[must_use]
pub fn context_fetch_path(path: &[u8]) -> Option<String> {
    let rest = path.strip_prefix(b"/").unwrap_or(path);
    let (name, trailing) = match rest.strip_suffix(b"/") {
        Some(name) => (name, true),
        None => (rest, false),
    };
    let mut out = String::from("/v1/context/");
    if name.is_empty() {
        return Some(out);
    }
    if !name_ok(name, true) {
        return None;
    }
    for (i, segment) in name.split(|&b| b == b'/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        for &b in segment {
            // The rule leaves only unreserved bytes, which need no escape;
            // any other byte is escaped all the same.
            if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_') {
                out.push(char::from(b));
            } else {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    if trailing {
        out.push('/');
    }
    Some(out)
}

/// The exit code of `/exit` or `/v1/complete` from the request's query
/// (GUEST-22, N21): `Ok(0)` without `code` or with an empty one; `Ok(n)` for
/// one `code` that is an optional `-` then decimal digits within a signed
/// 64-bit integer. Anything else, two `code` parameters included, is
/// `Err(value)`: the build completes with exit code 1 and the error
/// `exit code "<value>" could not be read`.
///
/// # Errors
///
/// The value that could not be read, as the error names it.
pub fn exit_code(query: Option<&str>) -> Result<i64, String> {
    let mut codes = query.unwrap_or_default().split('&').filter_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        (form_decode(key).as_deref() == Some("code")).then(|| form_decode(value))
    });
    let Some(first) = codes.next() else {
        return Ok(0);
    };
    if codes.next().is_some() {
        return Err("code given more than once".into());
    }
    let Some(value) = first else {
        return Err("not percent-encoded".into());
    };
    if value.is_empty() {
        return Ok(0);
    }
    let digits = value.strip_prefix('-').unwrap_or(&value);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(value);
    }
    value.parse().map_err(|_| value.clone())
}

/// A query component decoded as a form value: `+` is a space; `None` when
/// it is not percent-encoded or not UTF-8.
fn form_decode(text: &str) -> Option<String> {
    String::from_utf8(percent_decode(&text.replace('+', " "))?).ok()
}

/// The completion error of an exit code that could not be read (N21).
#[must_use]
pub fn unreadable_exit_code(value: &str) -> String {
    format!("exit code \"{value}\" could not be read")
}

/// A capture's name (COLLOUT-16, N15): the Go relay's shape,
/// `<seq, three digits at least>-<method>-<host, ':' as '-'>[-<path>]`, the
/// path without its leading `/`, `/` as `-` and cut at 80 bytes, then `.`
/// and `suffix`. Every byte outside `[A-Za-z0-9._-]` becomes `_`, and the
/// whole is at most [`MAX_NAME`] bytes: the host and the path are cut
/// first, the path before the host. It starts with a digit, so it is never
/// empty or only dots.
#[must_use]
pub fn capture_name(seq: u64, method: &str, host: &str, path: &str, suffix: &str) -> String {
    let clean = |s: &str| -> String {
        s.bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_') {
                    char::from(b)
                } else {
                    '_'
                }
            })
            .collect()
    };
    let head = format!("{seq:03}-{}-", clean(method));
    let tail = if suffix.is_empty() {
        String::new()
    } else {
        format!(".{}", clean(suffix))
    };
    let mut host = clean(&host.replace(':', "-"));
    let path = path.strip_prefix('/').unwrap_or(path).replace('/', "-");
    let mut path = clean(&path);
    path.truncate(80);
    let fixed = head.len() + tail.len();
    let room = MAX_NAME.saturating_sub(fixed);
    let path_len = |p: &str| if p.is_empty() { 0 } else { p.len() + 1 };
    if host.len() + path_len(&path) > room {
        let keep = room.saturating_sub(host.len() + 1);
        path.truncate(keep);
        if path_len(&path) == 1 {
            path.clear();
        }
    }
    if host.len() + path_len(&path) > room {
        host.truncate(room);
    }
    let mut name = head;
    name.push_str(&host);
    if !path.is_empty() {
        name.push('-');
        name.push_str(&path);
    }
    name.push_str(&tail);
    // A method so long that nothing else fits is cut last.
    name.truncate(MAX_NAME);
    name
}

#[cfg(test)]
mod tests;
