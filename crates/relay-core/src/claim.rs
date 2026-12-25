//! The claim's body, read and checked (`relay-claim` CLAIM-17 to CLAIM-33,
//! CLAIM-52, CLAIM-53, CLAIM-55, CLAIM-56), as a pure function of the body, the
//! relay's mode and whether its tunnel is open.
//!
//! The body is decoded strictly (N7): member names match case, no member is
//! repeated, nothing follows the object, byte strings are standard base64
//! with padding, and `null` is refused for every member but
//! `upstream_ca_certs`, whose `null` means no upstream TLS. The same holds
//! inside `environment` and `build_link`.
//!
//! The checks run in the order the relay's start takes them (design, "Start",
//! step 1): what makes a claim invalid (`400 invalid claim: `), then what the
//! relay's mode cannot apply (`400 claim refused: `), then what an accepted
//! claim cannot start with (`500 relay start failed: `): the environment
//! (D6) and a `collector_url` the relay cannot request. What only the
//! platform can tell, the build interface's addresses, is checked after this
//! by the entry point.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

use crate::{base64, cbor, json};
use json::Value;

/// The largest claim body the relay reads (CLAIM-52).
pub const MAX_BODY: usize = 16 << 20;

/// The largest environment payload, decoded (CLAIM-53).
pub const MAX_PAYLOAD: usize = 1 << 20;

/// The `collector_url` that selects the claimant's tunnel (CLAIM-22).
pub const TUNNEL_URL: &str = "http://collector.tunnel";

/// The relay modes relay-core serves claims for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The relay owns the build link's segment on a kernel interface.
    Vm,
    /// The relay sits in a container the launcher addresses.
    Container,
    /// The relay runs its own stack on a frame link, whose segment the
    /// claim's `build_link` gives (CLAIM-39, FORM-28).
    Host,
}

/// Why a claim is not taken: the reply's status and body follow from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// `400 invalid claim: ` (CLAIM-18 and the field rules).
    Invalid(String),
    /// `400 claim refused: ` (CLAIM-32, CLAIM-40, CLAIM-49, CLAIM-56).
    Refused(String),
    /// `500 relay start failed: ` (CLAIM-50): the relay is then spent.
    StartFailed(String),
}

impl Refusal {
    /// The reply's status code.
    #[must_use]
    pub fn status(&self) -> u16 {
        match self {
            Self::Invalid(_) | Self::Refused(_) => 400,
            Self::StartFailed(_) => 500,
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(why) => write!(f, "invalid claim: {why}"),
            Self::Refused(why) => write!(f, "claim refused: {why}"),
            Self::StartFailed(why) => write!(f, "relay start failed: {why}"),
        }
    }
}

/// What the relay captures of the build's proxied exchanges (CLAIM-25).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capture {
    /// `none`, the empty string or no field.
    Nothing,
    /// `headers`.
    Headers,
    /// `bodies`.
    Bodies,
    /// `all`: headers and bodies.
    All,
}

/// How long the completion waits for the exchanges in progress (CLAIM-57,
/// GUEST-61).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Trailing {
    /// 0, or no field: not at all.
    #[default]
    None,
    /// A positive number: at most that many seconds.
    Seconds(u64),
    /// -1: until every one has ended.
    Unlimited,
}

/// A collector the relay requests itself (CLAIM-23): `http` only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CollectorUrl {
    /// The host: a name, an IPv4 address or a bracketed IPv6 address.
    pub host: String,
    /// The port, 80 when the URL gives none.
    pub port: u16,
    /// The base path with every trailing `/` removed; the protocol's paths,
    /// each starting `/v1/`, are appended to it.
    pub base_path: String,
}

/// Where the collector is (CLAIM-22, CLAIM-23).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Collector {
    /// On the tunnel the claimant opened.
    Tunnel,
    /// At a base URL the relay requests itself.
    Url(CollectorUrl),
}

/// The build's base environment, checked (CLAIM-28).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Environment {
    /// The payload's type.
    pub kind: String,
    /// The payload, decoded.
    pub payload: Vec<u8>,
    /// The CBOR metadata, decoded: one map with distinct text keys.
    pub metadata: Vec<u8>,
}

/// The build link (CLAIM-29).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildLink {
    /// The segment's network address.
    pub network: Ipv4Addr,
    /// The segment's prefix length, from 8 to 30.
    pub len: u8,
    /// The relay's address on it.
    pub relay: Ipv4Addr,
    /// The build environment's address on it.
    pub guest: Ipv4Addr,
}

impl BuildLink {
    /// Whether `addr` lies inside the segment.
    #[must_use]
    pub fn contains(&self, addr: Ipv4Addr) -> bool {
        inside(self.network, self.len, addr)
    }
}

/// A claim the relay can start with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claim {
    /// Where the collector is.
    pub collector: Collector,
    /// The collector's bearer token; `None` when empty or absent (CLAIM-24).
    pub collector_token: Option<String>,
    /// What to capture.
    pub capture: Capture,
    /// The roots of upstream TLS, each a DER certificate; `None` for `null`,
    /// no upstream TLS at all (CLAIM-26).
    pub upstream_roots: Option<Vec<Vec<u8>>>,
    /// The build's base environment.
    pub environment: Option<Environment>,
    /// The build link.
    pub build_link: Option<BuildLink>,
    /// The resolvers, in order (CLAIM-31): never empty.
    pub upstream_dns: Vec<Ipv4Addr>,
    /// How long the build may run, in seconds (CLAIM-55).
    pub build_timeout_seconds: Option<u64>,
    /// The exceptions to the addresses the relay refuses upstream, each a
    /// network and its prefix length, an address with 32 (CLAIM-56); empty
    /// when the claim gives none.
    pub upstream_allow: Vec<(Ipv4Addr, u8)>,
    /// How long the completion waits for the exchanges in progress.
    pub trailing_download_timeout: Trailing,
}

/// The members of the claim, in the order the rules look at them.
const MEMBERS: [&str; 10] = [
    "collector_url",
    "collector_token",
    "capture_mode",
    "upstream_ca_certs",
    "environment",
    "build_link",
    "upstream_dns",
    "build_timeout_seconds",
    "upstream_allow",
    "trailing_download_timeout_seconds",
];

/// Reads a claim's body, for a relay in `mode` whose tunnel is open or not.
///
/// # Errors
///
/// The [`Refusal`] the relay answers, in the order of the module's
/// documentation: the first problem found.
pub fn read(body: &[u8], mode: Mode, tunnel_open: bool) -> Result<Claim, Refusal> {
    let invalid = |why: String| Refusal::Invalid(why);
    if body.len() > MAX_BODY {
        return Err(invalid("the body is over 16 MiB".into()));
    }
    let value = json::parse(body).map_err(|e| invalid(e.to_string()))?;
    let Value::Object(members) = value else {
        return Err(invalid(format!(
            "the body is {}, not a JSON object",
            value.kind()
        )));
    };
    let fields = Fields::new(members, &MEMBERS, "", &["upstream_ca_certs"]).map_err(invalid)?;

    let collector_url = fields.string("collector_url").map_err(invalid)?;
    let collector_url = match collector_url {
        Some(url) if !url.is_empty() => url,
        _ => return Err(invalid("collector_url is required".into())),
    };
    if collector_url == TUNNEL_URL && !tunnel_open {
        return Err(invalid(
            "collector_url selects the tunnel, but none is open".into(),
        ));
    }
    let collector_token = fields
        .string("collector_token")
        .map_err(invalid)?
        .filter(|t| !t.is_empty());
    let capture =
        capture(fields.string("capture_mode").map_err(invalid)?.as_deref()).map_err(invalid)?;
    let upstream_roots = upstream_roots(fields.get("upstream_ca_certs")).map_err(invalid)?;
    let environment = match fields.get("environment") {
        None => None,
        Some(v) => Some(raw_environment(v).map_err(invalid)?),
    };
    let build_link = match fields.get("build_link") {
        None => None,
        Some(v) => Some(build_link(v).map_err(|why| invalid(format!("build_link: {why}")))?),
    };
    let upstream_dns = match fields.get("upstream_dns") {
        None => None,
        Some(v) => Some(
            upstream_dns(v, build_link.as_ref())
                .map_err(|why| invalid(format!("upstream_dns: {why}")))?,
        ),
    };
    let build_timeout_seconds = match fields.get("build_timeout_seconds") {
        None => None,
        Some(v) => Some(positive_integer(v).ok_or_else(|| {
            invalid("build_timeout_seconds: not a positive integer of seconds".into())
        })?),
    };
    let upstream_allow = match fields.get("upstream_allow") {
        None => Vec::new(),
        Some(v) => upstream_allow(v, build_link.as_ref())
            .map_err(|why| invalid(format!("upstream_allow: {why}")))?,
    };
    let trailing_download_timeout =
        trailing_download_timeout(fields.get("trailing_download_timeout_seconds"))
            .map_err(invalid)?;

    let refused = |why: &str| Refusal::Refused(why.into());
    let Some(upstream_dns) = upstream_dns else {
        return Err(refused(
            "upstream_dns is absent and the relay has no resolver configuration",
        ));
    };
    if mode == Mode::Container && build_link.is_some() {
        return Err(refused("build_link: container mode does not take one"));
    }
    if mode == Mode::Container && !upstream_allow.is_empty() {
        return Err(refused("upstream_allow: container mode does not take one"));
    }
    if mode == Mode::Host && build_link.is_none() {
        return Err(refused("build_link: host mode needs one"));
    }

    let environment = match environment {
        None => None,
        Some(raw) => Some(
            check_environment(raw)
                .map_err(|why| Refusal::StartFailed(format!("environment: {why}")))?,
        ),
    };
    let collector = if collector_url == TUNNEL_URL {
        Collector::Tunnel
    } else {
        Collector::Url(
            collector_url_of(&collector_url)
                .map_err(|why| Refusal::StartFailed(format!("collector_url: {why}")))?,
        )
    };
    Ok(Claim {
        collector,
        collector_token,
        capture,
        upstream_roots,
        environment,
        build_link,
        upstream_dns,
        build_timeout_seconds,
        upstream_allow,
        trailing_download_timeout,
    })
}

/// An object's members, checked against the names a version knows: an
/// unknown name and a `null` value (unless the name may be `null`) are
/// refused here.
struct Fields {
    members: Vec<(String, Value)>,
    prefix: &'static str,
}

impl Fields {
    fn new(
        members: Vec<(String, Value)>,
        known: &[&str],
        prefix: &'static str,
        nullable: &[&str],
    ) -> Result<Self, String> {
        for (name, value) in &members {
            if !known.contains(&name.as_str()) {
                return Err(format!("{prefix}unknown field \"{name}\""));
            }
            if *value == Value::Null && !nullable.contains(&name.as_str()) {
                return Err(format!("{prefix}the member \"{name}\" is null"));
            }
        }
        Ok(Self { members, prefix })
    }

    fn get(&self, name: &str) -> Option<&Value> {
        self.members.iter().find(|(n, _)| n == name).map(|(_, v)| v)
    }

    fn string(&self, name: &str) -> Result<Option<String>, String> {
        match self.get(name) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(other) => Err(format!(
                "{}{name}: {} where a string is required",
                self.prefix,
                other.kind()
            )),
        }
    }
}

fn capture(mode: Option<&str>) -> Result<Capture, String> {
    match mode {
        None | Some("" | "none") => Ok(Capture::Nothing),
        Some("headers") => Ok(Capture::Headers),
        Some("bodies") => Ok(Capture::Bodies),
        Some("all") => Ok(Capture::All),
        Some(other) => Err(format!(
            "capture_mode: \"{other}\" is not headers, bodies, all, none or empty"
        )),
    }
}

fn upstream_roots(value: Option<&Value>) -> Result<Option<Vec<Vec<u8>>>, String> {
    let entries = match value {
        None => {
            return Err("upstream_ca_certs is required: a non-empty list of PEM bundles, or null for no upstream TLS".into());
        }
        Some(Value::Null) => return Ok(None),
        Some(Value::Array(entries)) => entries,
        Some(other) => {
            return Err(format!(
                "upstream_ca_certs: {} where a list of PEM bundles or null is required",
                other.kind()
            ));
        }
    };
    if entries.is_empty() {
        return Err("upstream_ca_certs: the list is empty; send null for no upstream TLS".into());
    }
    let mut roots = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        let Value::String(text) = entry else {
            return Err(format!(
                "upstream_ca_certs[{i}]: {} where a PEM bundle is required",
                entry.kind()
            ));
        };
        let certs =
            pem_certificates(text).map_err(|why| format!("upstream_ca_certs[{i}]: {why}"))?;
        if certs.is_empty() {
            return Err(format!("upstream_ca_certs[{i}] holds no PEM certificate"));
        }
        for cert in &certs {
            crate::tls::check_root(cert).map_err(|why| format!("upstream_ca_certs[{i}]: {why}"))?;
        }
        roots.extend(certs);
    }
    Ok(Some(roots))
}

/// The DER bodies of the `CERTIFICATE` blocks of a PEM bundle (RFC 7468):
/// text outside the blocks and blocks of other labels are passed over, as
/// PEM allows. Each body must be base64 and one DER `SEQUENCE`; that it is a
/// certificate the TLS library accepts is checked by the caller.
fn pem_certificates(text: &str) -> Result<Vec<Vec<u8>>, String> {
    const BEGIN: &str = "-----BEGIN ";
    let mut certs = Vec::new();
    let mut lines = text.lines().map(str::trim_end);
    while let Some(line) = lines.next() {
        let Some(label) = line
            .strip_prefix(BEGIN)
            .and_then(|l| l.strip_suffix("-----"))
        else {
            continue;
        };
        let end = format!("-----END {label}-----");
        let mut body = Vec::new();
        let mut ended = false;
        for line in lines.by_ref() {
            if line == end {
                ended = true;
                break;
            }
            body.extend(line.bytes().filter(|b| !b.is_ascii_whitespace()));
        }
        if !ended {
            return Err(format!("a {label} block has no end line"));
        }
        if label != "CERTIFICATE" {
            continue;
        }
        let der =
            base64::decode(&body).map_err(|_| "a CERTIFICATE block is not base64".to_owned())?;
        if !der_sequence(&der) {
            return Err("a CERTIFICATE block is not a DER certificate".into());
        }
        certs.push(der);
    }
    Ok(certs)
}

/// Whether `der` is exactly one DER `SEQUENCE`, its length in the shortest
/// form.
fn der_sequence(der: &[u8]) -> bool {
    let [0x30, first, rest @ ..] = der else {
        return false;
    };
    let (len, content) = match *first {
        n @ 0..=0x7f => (usize::from(n), rest),
        n @ 0x81..=0x84 => {
            let width = usize::from(n & 0x7f);
            let Some((digits, content)) = rest.split_at_checked(width) else {
                return false;
            };
            if digits[0] == 0 || (width == 1 && digits[0] < 0x80) {
                return false;
            }
            let len = digits
                .iter()
                .fold(0usize, |acc, &d| (acc << 8) | usize::from(d));
            (len, content)
        }
        _ => return false,
    };
    content.len() == len
}

/// The environment as the claim gives it, its byte strings decoded.
struct RawEnvironment {
    kind: Option<String>,
    payload: Vec<u8>,
    metadata: Vec<u8>,
}

fn raw_environment(value: &Value) -> Result<RawEnvironment, String> {
    let Value::Object(members) = value else {
        return Err(format!(
            "environment: {} where an object is required",
            value.kind()
        ));
    };
    let fields = Fields::new(
        members.clone(),
        &["type", "payload", "metadata"],
        "environment: ",
        &[],
    )?;
    let bytes = |name: &str| -> Result<Vec<u8>, String> {
        match fields.string(name)? {
            // An absent byte string is empty: CLAIM-28 makes an empty one a
            // start failure, as the Go relay does.
            None => Ok(Vec::new()),
            Some(text) => base64::decode(text.as_bytes())
                .map_err(|_| format!("environment: {name} is not standard base64 with padding")),
        }
    };
    Ok(RawEnvironment {
        kind: fields.string("type")?,
        payload: bytes("payload")?,
        metadata: bytes("metadata")?,
    })
}

/// CLAIM-28 and CLAIM-53: the environment is usable.
fn check_environment(raw: RawEnvironment) -> Result<Environment, String> {
    if raw.payload.is_empty() {
        return Err("the payload is empty".into());
    }
    if raw.payload.len() > MAX_PAYLOAD {
        return Err("the payload is over 1 MiB".into());
    }
    let kind = payload_type(&raw.payload)?;
    if let Some(given) = raw.kind.filter(|k| !k.is_empty())
        && given != kind
    {
        return Err(format!(
            "type \"{given}\" differs from the payload's, \"{kind}\""
        ));
    }
    cbor::check_map(&raw.metadata).map_err(|e| format!("metadata: {e}"))?;
    Ok(Environment {
        kind,
        payload: raw.payload,
        metadata: raw.metadata,
    })
}

/// The type a payload names (CLAIM-28).
fn payload_type(payload: &[u8]) -> Result<String, String> {
    let value = json::parse(payload).map_err(|e| format!("the payload is {e}"))?;
    let Value::Object(members) = value else {
        return Err(format!(
            "the payload is {}, not a JSON object",
            value.kind()
        ));
    };
    let get = |name: &str| members.iter().find(|(n, _)| n == name).map(|(_, v)| v);
    if let Some(kind) = get("type") {
        return match kind {
            Value::String(s) if !s.is_empty() => Ok(s.clone()),
            _ => Err("the payload's type is not a non-empty string".into()),
        };
    }
    let manifest = get("layers").is_some()
        || get("manifests").is_some()
        || matches!(get("mediaType"), Some(Value::String(m)) if m.contains("manifest") || m.contains("image.index"));
    if get("schemaVersion").is_some() && manifest {
        Ok("oci-image/v1".into())
    } else {
        Err("the payload names no type".into())
    }
}

fn ipv4(value: Option<&Value>, name: &str) -> Result<Ipv4Addr, String> {
    match value {
        None => Err(format!("{name} is required")),
        Some(Value::String(s)) => s
            .parse()
            .map_err(|_| format!("{name} \"{s}\" is not an IPv4 address")),
        Some(other) => Err(format!(
            "{name}: {} where a string is required",
            other.kind()
        )),
    }
}

fn mask(len: u8) -> u32 {
    u32::MAX
        .checked_shl(32_u32.saturating_sub(u32::from(len)))
        .unwrap_or(0)
}

/// The network `addr` lies in at prefix length `len`.
#[must_use]
pub fn network(addr: Ipv4Addr, len: u8) -> Ipv4Addr {
    Ipv4Addr::from(u32::from(addr) & mask(len))
}

/// The IPv4 address and prefix length of a network in CIDR form, its host
/// bits as given.
fn cidr(text: &str) -> Option<(Ipv4Addr, u8)> {
    let (addr, len) = text.split_once('/')?;
    // The schema's lengths have no leading zero: "/08" is no length.
    let leading_zero = len.len() == 2 && len.starts_with('0');
    if len.len() > 2 || leading_zero || !len.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let len = len.parse().ok().filter(|&l| l <= 32)?;
    Some((addr.parse().ok()?, len))
}

/// Whether `addr` lies inside `network`/`len`, `network` holding no host
/// bits.
#[must_use]
pub fn inside(network: Ipv4Addr, len: u8, addr: Ipv4Addr) -> bool {
    u32::from(addr) & mask(len) == u32::from(network)
}

/// 0.0.0.0/8, loopback, link-local, multicast or class E (CLAIM-29).
fn unusable(addr: Ipv4Addr) -> bool {
    addr.octets()[0] == 0
        || addr.is_loopback()
        || addr.is_link_local()
        || addr.is_multicast()
        || addr.octets()[0] >= 240
}

fn build_link(value: &Value) -> Result<BuildLink, String> {
    let Value::Object(members) = value else {
        return Err(format!("{} where an object is required", value.kind()));
    };
    let fields = Fields::new(members.clone(), &["prefix", "relay", "guest"], "", &[])?;
    let prefix = match fields.get("prefix") {
        None => return Err("prefix is required".into()),
        Some(Value::String(s)) => s.clone(),
        Some(other) => {
            return Err(format!(
                "prefix: {} where a string is required",
                other.kind()
            ));
        }
    };
    let (network, len) = cidr(&prefix)
        .ok_or_else(|| format!("prefix \"{prefix}\" is not an IPv4 network in CIDR form"))?;
    if !(8..=30).contains(&len) {
        return Err(format!(
            "prefix \"{prefix}\": the length is not from 8 to 30"
        ));
    }
    if u32::from(network) & !mask(len) != 0 {
        return Err(format!(
            "prefix \"{prefix}\" is not its own network address"
        ));
    }
    let relay = ipv4(fields.get("relay"), "relay")?;
    let guest = ipv4(fields.get("guest"), "guest")?;
    let broadcast = Ipv4Addr::from(u32::from(network) | !mask(len));
    for (name, addr) in [("relay", relay), ("guest", guest)] {
        if !inside(network, len, addr) {
            return Err(format!("{name} {addr} is outside {prefix}"));
        }
        if addr == network || addr == broadcast {
            return Err(format!(
                "{name} {addr} is the network or broadcast address of {prefix}"
            ));
        }
    }
    if relay == guest {
        return Err("relay and guest are the same address".into());
    }
    for (name, addr) in [("prefix", network), ("relay", relay), ("guest", guest)] {
        if unusable(addr) {
            return Err(format!(
                "{name} {addr} is in 0.0.0.0/8, loopback, link-local, multicast or class E"
            ));
        }
    }
    Ok(BuildLink {
        network,
        len,
        relay,
        guest,
    })
}

fn upstream_dns(value: &Value, link: Option<&BuildLink>) -> Result<Vec<Ipv4Addr>, String> {
    let Value::Array(entries) = value else {
        return Err(format!("{} where a list is required", value.kind()));
    };
    if entries.is_empty() {
        return Err("the list is empty".into());
    }
    let mut out = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        let addr = ipv4(Some(entry), &format!("[{i}]"))?;
        if addr.is_unspecified() || addr.is_multicast() || addr.is_broadcast() {
            return Err(format!(
                "[{i}] {addr} is the unspecified, a multicast or the broadcast address"
            ));
        }
        if link.is_some_and(|l| l.contains(addr)) {
            return Err(format!("[{i}] {addr} is inside the build_link"));
        }
        out.push(addr);
    }
    Ok(out)
}

/// The networks an exception may lie in: the private and link-local ones, and
/// the cloud metadata address outside them (CLAIM-56).
const EXCEPTABLE: [(Ipv4Addr, u8); 5] = [
    (Ipv4Addr::new(10, 0, 0, 0), 8),
    (Ipv4Addr::new(172, 16, 0, 0), 12),
    (Ipv4Addr::new(192, 168, 0, 0), 16),
    (Ipv4Addr::new(169, 254, 0, 0), 16),
    (Ipv4Addr::new(100, 100, 100, 200), 32),
];

/// The exceptions of `upstream_allow` (CLAIM-56), whatever the relay's mode.
fn upstream_allow(value: &Value, link: Option<&BuildLink>) -> Result<Vec<(Ipv4Addr, u8)>, String> {
    let Value::Array(entries) = value else {
        return Err(format!("{} where a list is required", value.kind()));
    };
    if entries.is_empty() {
        return Err("the list is empty".into());
    }
    let mut out = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        let Value::String(text) = entry else {
            return Err(format!(
                "[{i}]: {} where a string is required",
                entry.kind()
            ));
        };
        let (addr, len) = text
            .parse()
            .ok()
            .map(|addr| (addr, 32))
            .or_else(|| cidr(text))
            .ok_or_else(|| format!("[{i}] \"{text}\" is not an IPv4 address or network"))?;
        if network(addr, len) != addr {
            return Err(format!("[{i}] \"{text}\" is not its own network address"));
        }
        let within =
            |outer: Ipv4Addr, outer_len: u8| len >= outer_len && inside(outer, outer_len, addr);
        if !EXCEPTABLE.iter().any(|&(outer, l)| within(outer, l)) {
            return Err(format!(
                "[{i}] \"{text}\" is not a private or link-local address"
            ));
        }
        if link.is_some_and(|l| within(l.network, l.len)) {
            return Err(format!("[{i}] \"{text}\" is inside the build_link"));
        }
        out.push((addr, len));
    }
    Ok(out)
}

/// A JSON number written as decimal digits with no sign, fraction or
/// exponent, from 1 to `u64::MAX`.
fn positive_integer(value: &Value) -> Option<u64> {
    let Value::Number(text) = value else {
        return None;
    };
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|&n| n > 0)
}

/// The wait of `trailing_download_timeout_seconds` (CLAIM-57): `-1`, `0` or a
/// positive integer up to `i64::MAX`; no field is 0.
fn trailing_download_timeout(value: Option<&Value>) -> Result<Trailing, String> {
    let Some(value) = value else {
        return Ok(Trailing::None);
    };
    match value {
        Value::Number(text) if text == "-1" => Some(Trailing::Unlimited),
        Value::Number(text) if text == "0" => Some(Trailing::None),
        _ => positive_integer(value)
            .filter(|&n| i64::try_from(n).is_ok())
            .map(Trailing::Seconds),
    }
    .ok_or_else(|| {
        "trailing_download_timeout_seconds is not -1, 0 or a positive integer of seconds".into()
    })
}

/// The collector's base URL (CLAIM-23): `http://host[:port][/path]`, with
/// no user information, query or fragment.
fn collector_url_of(url: &str) -> Result<CollectorUrl, String> {
    if url
        .get(..8)
        .is_some_and(|s| s.eq_ignore_ascii_case("https://"))
    {
        return Err("https needs roots this relay does not have".into());
    }
    let Some(rest) = url.strip_prefix("http://") else {
        return Err(format!("\"{url}\" is not an http URL"));
    };
    if rest
        .bytes()
        .any(|b| !b.is_ascii_graphic() || matches!(b, b'?' | b'#' | b'\\'))
    {
        return Err(format!(
            "\"{url}\" holds a query, a fragment, white space or a character a URL may not"
        ));
    }
    let (authority, path) = rest.find('/').map_or((rest, ""), |at| rest.split_at(at));
    if authority.contains('@') {
        return Err(format!("\"{url}\" holds user information"));
    }
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let (addr, after) = bracketed
            .split_once(']')
            .ok_or_else(|| format!("\"{url}\" has no ']' after its IPv6 address"))?;
        addr.parse::<Ipv6Addr>()
            .map_err(|_| format!("\"{url}\": \"{addr}\" is not an IPv6 address"))?;
        (format!("[{addr}]"), after)
    } else {
        let at = authority.find(':').unwrap_or(authority.len());
        let (host, after) = authority.split_at(at);
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
        {
            return Err(format!(
                "\"{url}\" has no host name or address the relay can use"
            ));
        }
        (host.to_ascii_lowercase(), after)
    };
    let port = match port.strip_prefix(':') {
        None if port.is_empty() => 80,
        Some(digits) if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => digits
            .parse::<u16>()
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| format!("\"{url}\": the port is not from 1 to 65535"))?,
        _ => return Err(format!("\"{url}\": the port is not from 1 to 65535")),
    };
    Ok(CollectorUrl {
        host,
        port,
        base_path: path.trim_end_matches('/').to_owned(),
    })
}

pub mod endpoint;
pub mod token;

#[cfg(test)]
mod tests;
