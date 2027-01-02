//! The boot keys: the words of the kernel command line that start
//! `warden.`, the relay's pre-claim values only, or, where the command line
//! says `warden.keys=seed`, the words of the relay seed's file
//! ([`crate::seed`]). A word that is not one of them, or whose value is
//! malformed, stops the boot. No refusal prints the claim token.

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

/// Where the boot keys are, as the kernel command line says.
#[derive(Debug, PartialEq, Eq)]
pub enum Source {
    /// On the command line itself, as on every image but Hyper-V's.
    CommandLine(Given),
    /// `warden.keys=seed`: in the relay seed alone.
    Seed,
}

/// Where the command line says the keys are. With `warden.keys=seed` no
/// other `warden.` word may be on it, so that no key is read from two
/// places; without it, the command line's own keys.
///
/// # Errors
///
/// A `warden.keys` other than `seed`, a key beside `warden.keys=seed`, or
/// the command line's own refusals ([`Given::read`]).
pub fn source(cmdline: &str) -> Result<Source, String> {
    let words: Vec<&str> = cmdline
        .split_ascii_whitespace()
        .filter(|w| w.starts_with("warden."))
        .collect();
    let key = |word: &str| word.split_once('=').map_or(word, |(k, _)| k).to_owned();
    let Some(keys) = words.iter().find(|w| key(w) == "warden.keys") else {
        return Given::read(cmdline).map(Source::CommandLine);
    };
    match keys.split_once('=') {
        Some((_, "seed")) => {}
        Some(_) => return Err(format!("{keys}: want seed")),
        None => return Err(format!("{keys} is not a boot key")),
    }
    match words.iter().find(|w| key(w) != "warden.keys") {
        Some(other) => Err(format!(
            "{} on the kernel command line: with warden.keys=seed the relay seed alone carries the boot keys",
            key(other)
        )),
        None => Ok(Source::Seed),
    }
}

/// Which text the keys are read from: the two read the same keys, but
/// `warden.seed` belongs to the seed alone, and the seed holds nothing but
/// keys.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    CommandLine,
    Seed,
}

/// The boot keys the command line or the seed gave, each well formed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Given {
    /// The keys' names, in order, for the console.
    pub names: Vec<String>,
    /// `warden.seed=1` was read: the seed's format is the one this init knows.
    seed: bool,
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
        Self::words(cmdline, Origin::CommandLine)
    }

    /// Reads the relay seed's `warden-relay.conf`: one key to a line, by the
    /// command line's rules, and `warden.seed=1` among them.
    ///
    /// # Errors
    ///
    /// Which word is no boot key, or malformed, or that `warden.seed=1` is
    /// missing.
    pub fn read_seed(text: &str) -> Result<Self, String> {
        let given = Self::words(text, Origin::Seed)?;
        if !given.seed {
            return Err("no relay seed (WARDENRELAY): no warden.seed=1".to_owned());
        }
        Ok(given)
    }

    fn words(text: &str, origin: Origin) -> Result<Self, String> {
        let mut given = Self::default();
        for word in text.split_ascii_whitespace() {
            if !word.starts_with("warden.") {
                // The kernel's own words share the command line; the seed is
                // the host's file of keys, and holds nothing else. Its key
                // alone is named, as a value might be a token.
                if origin == Origin::Seed {
                    let key = word.split_once('=').map_or(word, |(k, _)| k);
                    return Err(format!("{key} is not a boot key"));
                }
                continue;
            }
            let (key, value) = word
                .split_once('=')
                .ok_or_else(|| format!("{word} is not a boot key"))?;
            match key {
                "warden.seed" if origin == Origin::CommandLine => {
                    return Err(
                        "warden.seed is a key of the relay seed, not of the kernel command line"
                            .to_owned(),
                    );
                }
                "warden.seed" => {
                    if value != "1" {
                        return Err(format!("warden.seed={value} from the relay seed: want 1"));
                    }
                    given.seed = true;
                }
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

    /// The seed as the hyperv driver's `relayseed.go` renders it, word for
    /// word: its six lines, the token 64 lowercase hex digits.
    const DRIVER_SEED: &str = "warden.seed=1
warden.net=static
warden.nat_ip=192.168.0.10
warden.nat_prefix=24
warden.nat_gw=192.168.0.1
warden.claim_token=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
";

    #[test]
    fn the_hyperv_drivers_seed_is_read_and_settled() {
        let given = Given::read_seed(DRIVER_SEED).unwrap();
        assert_eq!(
            given.names,
            [
                "warden.seed",
                "warden.net",
                "warden.nat_ip",
                "warden.nat_prefix",
                "warden.nat_gw",
                "warden.claim_token"
            ]
        );
        assert_eq!(
            given.settle(),
            Ok((
                Upstream::Static {
                    address: Ipv4Addr::new(192, 168, 0, 10),
                    prefix: 24,
                    gateway: Ipv4Addr::new(192, 168, 0, 1),
                },
                "0123456789abcdef".repeat(4)
            ))
        );
        // dhcp stays the default in a seed, as on the command line.
        assert_eq!(
            Given::read_seed("warden.seed=1\nwarden.claim_token=t\n").and_then(Given::settle),
            Ok((Upstream::Dhcp, "t".to_owned()))
        );
    }

    /// Every refusal of a seed's own, in docs/running.md's words; the
    /// command line's refusals hold in it too, by the same code.
    #[test]
    fn a_seed_without_its_version_or_with_other_words_is_refused() {
        for (text, says) in [
            (
                "warden.claim_token=t",
                "no relay seed (WARDENRELAY): no warden.seed=1",
            ),
            ("", "no relay seed (WARDENRELAY): no warden.seed=1"),
            (
                "warden.seed=2 warden.claim_token=t",
                "warden.seed=2 from the relay seed: want 1",
            ),
            (
                "warden.seed=1 warden.claim_token=t warden.keys=seed",
                "warden.keys is not a boot key",
            ),
            // A word that is not a key is named by its key alone.
            ("warden.seed=1 console=secret", "console is not a boot key"),
            (
                "warden.seed=1 warden.nat_ip=192.0.2",
                "warden.nat_ip=192.0.2 is not a dotted quad",
            ),
        ] {
            assert_eq!(Given::read_seed(text), Err(says.to_owned()), "{text}");
        }
    }

    /// Where the keys are: `warden.keys=seed` alone on the command line
    /// sends the init to the seed; anything beside it, or another value, is
    /// refused; without it the command line is read, and `warden.seed` is
    /// not one of its keys.
    #[test]
    fn the_command_line_says_where_the_keys_are() {
        assert_eq!(
            source("console=ttyS0 quiet warden.keys=seed\n"),
            Ok(Source::Seed)
        );
        assert_eq!(
            source("console=ttyS0 warden.claim_token=t"),
            Ok(Source::CommandLine(
                Given::read("warden.claim_token=t").unwrap()
            ))
        );
        for (cmdline, says) in [
            (
                "warden.keys=seed warden.claim_token=t",
                "warden.claim_token on the kernel command line: with warden.keys=seed the relay seed alone carries the boot keys",
            ),
            (
                "warden.net=dhcp warden.keys=seed",
                "warden.net on the kernel command line: with warden.keys=seed the relay seed alone carries the boot keys",
            ),
            ("warden.keys=cmdline", "warden.keys=cmdline: want seed"),
            ("warden.keys=", "warden.keys=: want seed"),
            ("warden.keys", "warden.keys is not a boot key"),
            (
                "warden.seed=1 warden.claim_token=t",
                "warden.seed is a key of the relay seed, not of the kernel command line",
            ),
        ] {
            assert_eq!(source(cmdline), Err(says.to_owned()), "{cmdline}");
        }
    }
}
