//! The launch values, all from the kernel's command line: each `env=` word
//! is a variable of the relay's environment, and any other is an argument,
//! of which the relay takes none. A pure parser: either the values come out
//! or every problem found, each a line for the console.
//!
//! No value is defaulted. The kernel has built-in addresses for a missing
//! `HERMIT_IP`, `HERMIT_MASK` or `HERMIT_GATEWAY`, and may take the build
//! link's NIC as its own without `HERMIT_RAW_MAC`, so the relay refuses to
//! start without any one of them.

use std::ffi::OsString;
use std::fmt;
use std::net::Ipv4Addr;

use relay_core::claim::token;

/// The variable that holds the MAC address of the build link's NIC, which
/// the kernel then gives to the packet socket and not to its own stack.
const MAC: &str = "HERMIT_RAW_MAC";
/// The variable that holds the upstream address.
const IP: &str = "HERMIT_IP";
/// The variable that holds the upstream address's netmask.
const MASK: &str = "HERMIT_MASK";
/// The variable that holds the upstream network's gateway.
const GATEWAY: &str = "HERMIT_GATEWAY";

/// A NIC's MAC address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mac([u8; 6]);

impl fmt::Display for Mac {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let octets = self.0.map(|octet| format!("{octet:02x}"));
        f.write_str(&octets.join(":"))
    }
}

/// The upstream NIC's addressing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Upstream {
    /// `HERMIT_IP`: the relay's address.
    pub address: Ipv4Addr,
    /// `HERMIT_MASK`, as a prefix length.
    pub len: u8,
    /// `HERMIT_GATEWAY`.
    pub gateway: Ipv4Addr,
}

/// The launch values, every one of them given and well formed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    /// `HERMIT_RAW_MAC`: the build link's NIC.
    pub mac: Mac,
    /// The upstream NIC's addressing.
    pub upstream: Upstream,
    /// `WARDEN_CLAIM_TOKEN`: the token the claim must carry.
    pub token: String,
}

/// Reads the launch values from the environment `var` reads and `args`, the
/// arguments after the program's name.
///
/// # Errors
///
/// Every problem found, each as one line that starts `relay: `, in the order
/// docs/running.md lists the values, then the arguments.
pub fn parse(
    var: impl Fn(&str) -> Option<OsString>,
    args: impl IntoIterator<Item = OsString>,
) -> Result<Launch, Vec<String>> {
    let mut problems = Vec::new();
    let mut noted = |why: String| problems.push(format!("relay: {why}"));

    let mac = given(&var, MAC, "the MAC address of the build link's NIC")
        .and_then(|v| mac(&v).ok_or_else(|| format!("{MAC}={v} is not a MAC address")))
        .map_err(&mut noted);
    let address = address(&var, IP, "the upstream address").map_err(&mut noted);
    let len = given(&var, MASK, "the upstream address's netmask")
        .and_then(|v| netmask(&v).ok_or_else(|| format!("{MASK}={v} is not a netmask")))
        .map_err(&mut noted);
    let gateway =
        self::address(&var, GATEWAY, "the upstream network's gateway").map_err(&mut noted);
    let token = token::read(var(token::VAR)).map_err(&mut noted);
    for arg in args {
        noted(format!("unknown argument {:?}", arg.to_string_lossy()));
    }

    match (mac, address, len, gateway, token) {
        (Ok(mac), Ok(address), Ok(len), Ok(gateway), Ok(token)) if problems.is_empty() => {
            Ok(Launch {
                mac,
                upstream: Upstream {
                    address,
                    len,
                    gateway,
                },
                token,
            })
        }
        _ => Err(problems),
    }
}

/// The value of `name`, which is `what`.
fn given(
    var: &impl Fn(&str) -> Option<OsString>,
    name: &str,
    what: &str,
) -> Result<String, String> {
    var(name)
        // The kernel's command line is UTF-8; what is not is refused by the
        // value's own check, since no well-formed value holds U+FFFD.
        .map(|v| v.to_string_lossy().into_owned())
        .ok_or_else(|| format!("{name} is not set: the launcher gives {what} in it"))
}

fn address(
    var: &impl Fn(&str) -> Option<OsString>,
    name: &str,
    what: &str,
) -> Result<Ipv4Addr, String> {
    given(var, name, what).and_then(|v| {
        v.parse()
            .map_err(|_| format!("{name}={v} is not an IPv4 address"))
    })
}

/// Six pairs of hexadecimal digits with `:` between them, or `-`, the two
/// forms the kernel reads.
fn mac(value: &str) -> Option<Mac> {
    let separator = if value.contains('-') { '-' } else { ':' };
    let mut octets = [0; 6];
    let mut parts = value.split(separator);
    for octet in &mut octets {
        let part = parts.next()?;
        if part.len() != 2 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        *octet = u8::from_str_radix(part, 16).ok()?;
    }
    parts.next().is_none().then_some(Mac(octets))
}

/// The prefix length of a netmask in dotted-quad form: ones, then zeros,
/// and at least one of the ones.
fn netmask(value: &str) -> Option<u8> {
    let bits = u32::from(value.parse::<Ipv4Addr>().ok()?);
    let ones = bits.leading_ones();
    (ones > 0 && bits.count_ones() == ones)
        .then(|| u8::try_from(ones).ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: [(&str, &str); 5] = [
        ("HERMIT_RAW_MAC", "02:00:00:00:00:0a"),
        ("HERMIT_IP", "192.0.2.10"),
        ("HERMIT_MASK", "255.255.255.0"),
        ("HERMIT_GATEWAY", "192.0.2.1"),
        ("WARDEN_CLAIM_TOKEN", "t0k3n=="),
    ];

    /// The values of [`GOOD`], `name`'s replaced by `value`.
    fn with(name: &str, value: Option<&str>) -> Result<Launch, Vec<String>> {
        parse(
            |var| {
                let good = GOOD.iter().find(|(n, _)| *n == var).map(|(_, v)| *v);
                if var == name { value } else { good }.map(OsString::from)
            },
            [],
        )
    }

    #[test]
    fn reads_every_value() {
        let launch = with("", None).unwrap();
        assert_eq!(
            launch,
            Launch {
                mac: Mac([2, 0, 0, 0, 0, 10]),
                upstream: Upstream {
                    address: Ipv4Addr::new(192, 0, 2, 10),
                    len: 24,
                    gateway: Ipv4Addr::new(192, 0, 2, 1),
                },
                token: "t0k3n==".to_owned(),
            }
        );
        assert_eq!(launch.mac.to_string(), "02:00:00:00:00:0a");
        assert_eq!(
            with("HERMIT_RAW_MAC", Some("02-00-00-00-00-0A")).unwrap(),
            launch
        );
    }

    #[test]
    fn every_problem_is_a_line_of_its_own() {
        assert_eq!(
            parse(|_| None, ["-v".into(), "--mode=vm".into()]).unwrap_err(),
            [
                "relay: HERMIT_RAW_MAC is not set: the launcher gives the MAC address of the build link's NIC in it",
                "relay: HERMIT_IP is not set: the launcher gives the upstream address in it",
                "relay: HERMIT_MASK is not set: the launcher gives the upstream address's netmask in it",
                "relay: HERMIT_GATEWAY is not set: the launcher gives the upstream network's gateway in it",
                "relay: WARDEN_CLAIM_TOKEN is not set: the launcher gives the claim token in it",
                "relay: unknown argument \"-v\"",
                "relay: unknown argument \"--mode=vm\"",
            ]
        );
    }

    #[test]
    fn a_malformed_value_is_refused_by_name() {
        for (name, value, why) in [
            ("HERMIT_RAW_MAC", "", "is not a MAC address"),
            ("HERMIT_RAW_MAC", "02:00:00:00:00", "is not a MAC address"),
            (
                "HERMIT_RAW_MAC",
                "02:00:00:00:00:01:02",
                "is not a MAC address",
            ),
            (
                "HERMIT_RAW_MAC",
                "02:00:00:00:00:+1",
                "is not a MAC address",
            ),
            (
                "HERMIT_RAW_MAC",
                "02:00-00:00:00:01",
                "is not a MAC address",
            ),
            ("HERMIT_IP", "192.0.2", "is not an IPv4 address"),
            ("HERMIT_IP", "2001:db8::1", "is not an IPv4 address"),
            ("HERMIT_GATEWAY", "gw", "is not an IPv4 address"),
            ("HERMIT_MASK", "24", "is not a netmask"),
            ("HERMIT_MASK", "255.0.255.0", "is not a netmask"),
            ("HERMIT_MASK", "0.0.0.0", "is not a netmask"),
        ] {
            assert_eq!(
                with(name, Some(value)).unwrap_err(),
                [format!("relay: {name}={value} {why}")]
            );
        }
        assert_eq!(
            with("WARDEN_CLAIM_TOKEN", Some("")).unwrap_err(),
            ["relay: WARDEN_CLAIM_TOKEN is empty"]
        );
        // The value is not repeated: it may be most of a secret.
        assert_eq!(
            with("WARDEN_CLAIM_TOKEN", Some("a b")).unwrap_err(),
            ["relay: WARDEN_CLAIM_TOKEN holds characters a bearer token may not"]
        );
    }
}
