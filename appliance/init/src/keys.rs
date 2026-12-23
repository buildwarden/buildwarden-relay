//! The boot keys: the words of the kernel command line that start
//! `warden.`, the relay's pre-claim values only. A word that is not one of
//! them, or whose value is malformed, stops the boot. No refusal prints the
//! claim token.

use std::net::Ipv4Addr;

/// How the upstream link is addressed (`warden.net`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Upstream {
    /// `dhcp`, the default: by a lease.
    Dhcp,
    /// `static`: by `warden.nat_ip`, `warden.nat_prefix` and
    /// `warden.nat_gw`.
    Static {
        /// Its address.
        address: Ipv4Addr,
        /// The address's prefix length, 1 to 30.
        prefix: u8,
        /// Its gateway.
        gateway: Ipv4Addr,
    },
}

/// The boot keys the command line gave, each well formed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Given {
    /// The keys' names, in order, for the console.
    pub names: Vec<String>,
    fixed: bool,
    address: Option<Ipv4Addr>,
    prefix: Option<u8>,
    gateway: Option<Ipv4Addr>,
    token: Option<String>,
}

/// RFC 6750 b64token: one or more of `A-Z a-z 0-9 - . _ ~ + /`, then any
/// number of `=`.
fn is_token(value: &str) -> bool {
    let body = value.trim_end_matches('=');
    !body.is_empty()
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
}

/// A dotted quad: four numbers with no leading zero, which is what
/// `Ipv4Addr` parses.
fn quad(key: &str, value: &str) -> Result<Ipv4Addr, String> {
    value
        .parse()
        .map_err(|_| format!("{key}={value} is not a dotted quad"))
}

/// A prefix length, 1 to 30, in digits alone: `u8` would also parse `+5` and
/// `05`.
fn prefix(value: &str) -> Option<u8> {
    let digits = value.bytes().all(|b| b.is_ascii_digit()) && !value.starts_with('0');
    value
        .parse()
        .ok()
        .filter(|p| digits && (1..=30).contains(p))
}

impl Given {
    /// Reads the kernel command line. A key given twice has its last value.
    ///
    /// # Errors
    ///
    /// Which `warden.` word is no boot key, or malformed.
    pub fn read(cmdline: &str) -> Result<Self, String> {
        let mut given = Self::default();
        for word in cmdline.split_ascii_whitespace() {
            if !word.starts_with("warden.") {
                continue;
            }
            let (key, value) = word
                .split_once('=')
                .ok_or_else(|| format!("{word} is not a boot key"))?;
            match key {
                "warden.net" => {
                    given.fixed = match value {
                        "dhcp" => false,
                        "static" => true,
                        _ => return Err(format!("warden.net={value}: want dhcp or static")),
                    }
                }
                "warden.nat_ip" => given.address = Some(quad(key, value)?),
                "warden.nat_prefix" => {
                    given.prefix = Some(
                        prefix(value)
                            .ok_or_else(|| format!("warden.nat_prefix={value}: want 1 to 30"))?,
                    );
                }
                "warden.nat_gw" => given.gateway = Some(quad(key, value)?),
                "warden.claim_token" => {
                    if !is_token(value) {
                        return Err(
                            "warden.claim_token is not made of RFC 6750 b64token characters"
                                .to_owned(),
                        );
                    }
                    given.token = Some(value.to_owned());
                }
                "warden.dns" => {
                    return Err("warden.dns is not a boot key: send the relay's resolvers as upstream_dns in the claim".to_owned());
                }
                _ => return Err(format!("{key} is not a boot key")),
            }
            given.names.push(key.to_owned());
        }
        Ok(given)
    }

    /// The upstream's addressing and the claim token.
    ///
    /// # Errors
    ///
    /// Which key is missing.
    pub fn settle(self) -> Result<(Upstream, String), String> {
        let token = self
            .token
            .ok_or("warden.claim_token is missing: the relay requires a claim token")?;
        if !self.fixed {
            return Ok((Upstream::Dhcp, token));
        }
        let (Some(address), Some(prefix), Some(gateway)) =
            (self.address, self.prefix, self.gateway)
        else {
            return Err(
                "warden.net=static needs warden.nat_ip, warden.nat_prefix and warden.nat_gw"
                    .to_owned(),
            );
        };
        Ok((
            Upstream::Static {
                address,
                prefix,
                gateway,
            },
            token,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settle(cmdline: &str) -> Result<(Upstream, String), String> {
        Given::read(cmdline)?.settle()
    }

    const STATIC: &str = "warden.net=static warden.nat_ip=192.0.2.5 warden.nat_prefix=24 warden.nat_gw=192.0.2.1 warden.claim_token=tok";

    #[test]
    fn a_static_and_a_dhcp_command_line_are_read() {
        let address = Upstream::Static {
            address: Ipv4Addr::new(192, 0, 2, 5),
            prefix: 24,
            gateway: Ipv4Addr::new(192, 0, 2, 1),
        };
        let cmdline = format!("console=ttyS0 quiet {STATIC}\n");
        assert_eq!(settle(&cmdline), Ok((address, "tok".to_owned())));
        assert_eq!(
            Given::read(&cmdline).unwrap().names,
            [
                "warden.net",
                "warden.nat_ip",
                "warden.nat_prefix",
                "warden.nat_gw",
                "warden.claim_token"
            ]
        );
        // dhcp is the default, and leaves the static keys unused.
        for dhcp in [
            "warden.claim_token=a-._~+/Z9==",
            "warden.net=dhcp warden.nat_ip=192.0.2.5 warden.claim_token=a-._~+/Z9==",
        ] {
            assert_eq!(
                settle(dhcp),
                Ok((Upstream::Dhcp, "a-._~+/Z9==".to_owned())),
                "{dhcp}"
            );
        }
        // A word that only holds a key's name is not one.
        assert!(settle("x=warden.dns warden.claim_token=t").is_ok());
    }

    /// Every refusal of docs/running.md, "Boot keys", in its words.
    #[test]
    fn a_missing_or_malformed_key_is_refused() {
        let quad = |k: &str, v: &str| (format!("{k}={v}"), format!("{k}={v} is not a dotted quad"));
        let prefix = |v: &str| {
            (
                format!("warden.nat_prefix={v}"),
                format!("warden.nat_prefix={v}: want 1 to 30"),
            )
        };
        let token = |v: &str| {
            (
                format!("warden.claim_token={v}"),
                "warden.claim_token is not made of RFC 6750 b64token characters".to_owned(),
            )
        };
        let own = |word: &str, says: &str| (word.to_owned(), says.to_owned());
        let missing = "warden.net=static needs warden.nat_ip, warden.nat_prefix and warden.nat_gw";
        for (word, says) in [
            quad("warden.nat_ip", ""),
            quad("warden.nat_ip", "192.0.2"),
            quad("warden.nat_ip", "192.0.2.05"),
            quad("warden.nat_ip", "192.0.2.256"),
            quad("warden.nat_ip", "relay"),
            quad("warden.nat_gw", "192.0.2.1."),
            prefix(""),
            prefix("0"),
            prefix("31"),
            prefix("024"),
            prefix("+5"),
            prefix("-1"),
            token(""),
            token("=="),
            token("a=b"),
            token("a,b"),
            own("warden.net=", "warden.net=: want dhcp or static"),
            own("warden.net=DHCP", "warden.net=DHCP: want dhcp or static"),
            own("warden.net", "warden.net is not a boot key"),
            own("warden.other=1", "warden.other is not a boot key"),
            own(
                "warden.dns=192.0.2.53",
                "warden.dns is not a boot key: send the relay's resolvers as upstream_dns in the claim",
            ),
            own("warden.net=static", missing),
        ] {
            // Each beside a token, so that the word alone is what is wrong.
            assert_eq!(
                settle(&format!("warden.claim_token=t {word}")),
                Err(says),
                "{word}"
            );
        }
        assert_eq!(
            settle("quiet"),
            Err("warden.claim_token is missing: the relay requires a claim token".to_owned())
        );
        for key in ["warden.nat_ip", "warden.nat_prefix", "warden.nat_gw"] {
            let without: Vec<&str> = STATIC.split(' ').filter(|w| !w.starts_with(key)).collect();
            assert_eq!(settle(&without.join(" ")), Err(missing.to_owned()), "{key}");
        }
    }
}
