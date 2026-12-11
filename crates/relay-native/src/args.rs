//! The launch values (`relay-release-forms` FORM-28 and FORM-29), read by a
//! pure parser: the arguments and the claim token go in, and either the
//! values come out or every problem found, each a line for the standard
//! error.
//!
//! Only `--<name>=<value>` is accepted. The binary runs vm and container
//! mode; host mode, and its `--fd`, are refused. No value is detected or
//! defaulted.

use std::ffi::OsString;
use std::net::SocketAddr;

/// The usage block written after the refusals.
pub const USAGE: &str =
    "usage: relay --mode=container --claim-addr=<address>:<port> --build-if=<name>
       relay --mode=vm --claim-addr=<address>:<port> --build-if=<name>
       with the claim token in WARDEN_CLAIM_TOKEN";

/// The variable that holds the claim token (FORM-28).
pub const TOKEN_VAR: &str = "WARDEN_CLAIM_TOKEN";

/// The relay mode this binary runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The relay sits in a virtual machine and owns the build link's segment.
    Vm,
    /// The relay sits in a container whose interface the launcher addresses.
    Container,
}

impl Mode {
    /// The mode's name, as `--mode` takes it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Vm => "vm",
            Self::Container => "container",
        }
    }
}

/// The launch values, every one of them given and well formed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    /// `--mode`.
    pub mode: Mode,
    /// `--claim-addr`: where the claim endpoint listens.
    pub claim_addr: SocketAddr,
    /// `--build-if`: the build link's interface.
    pub build_if: String,
    /// `WARDEN_CLAIM_TOKEN`: the token the claim must carry.
    pub token: String,
}

/// The arguments the binary takes, in the order they are reported missing.
const NAMES: [&str; 3] = ["mode", "claim-addr", "build-if"];

/// Reads the launch values from `args`, the arguments after the program's
/// name, and `token`, the value of `WARDEN_CLAIM_TOKEN` when it is set.
///
/// # Errors
///
/// Every problem found, each as one line that starts `relay: `, in the
/// order of the arguments, then the values that are missing, then the token.
pub fn parse<I>(args: I, token: Option<OsString>) -> Result<Launch, Vec<String>>
where
    I: IntoIterator<Item = OsString>,
{
    let mut problems = Vec::new();
    let mut given: [Option<String>; 3] = [None, None, None];
    let mut fd = false;

    for arg in args {
        let Some(arg) = arg.to_str() else {
            problems.push(format!(
                "relay: argument {:?} is not UTF-8",
                arg.to_string_lossy()
            ));
            continue;
        };
        let Some(rest) = arg.strip_prefix("--") else {
            problems.push(single_dash(arg));
            continue;
        };
        let (name, value) = match rest.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (rest, None),
        };
        if name == "fd" {
            if !fd {
                problems.push("relay: --fd is taken in host mode only".to_owned());
            }
            fd = true;
            continue;
        }
        let Some(slot) = NAMES.iter().position(|known| *known == name) else {
            problems.push(format!("relay: unknown argument {arg:?}"));
            continue;
        };
        let Some(value) = value else {
            problems.push(format!(
                "relay: --{name} is not an argument: write --{name}=<value>"
            ));
            continue;
        };
        if given[slot].is_some() {
            problems.push(format!("relay: --{name} is given twice"));
            continue;
        }
        given[slot] = Some(value.to_owned());
    }

    let [mode, claim_addr, build_if] = given;
    let mode = read_mode(mode.as_deref(), &mut problems);
    let claim_addr = read_claim_addr(claim_addr, &mut problems);
    let build_if = read_build_if(build_if, mode, &mut problems);
    let token = read_token(token, &mut problems);

    match (mode, claim_addr, build_if, token) {
        (Some(mode), Some(claim_addr), Some(build_if), Some(token)) if problems.is_empty() => {
            Ok(Launch {
                mode,
                claim_addr,
                build_if,
                token,
            })
        }
        _ => Err(problems),
    }
}

/// The problem with an argument that does not start `--`: one of the
/// binary's names after a single dash, or anything else.
fn single_dash(arg: &str) -> String {
    if let Some(rest) = arg.strip_prefix('-') {
        let name = rest.split_once('=').map_or(rest, |(name, _)| name);
        if NAMES.contains(&name) || name == "fd" {
            return format!("relay: -{name} is not an argument: write --{name}=<value>");
        }
    }
    format!("relay: unknown argument {arg:?}")
}

fn read_mode(value: Option<&str>, problems: &mut Vec<String>) -> Option<Mode> {
    match value {
        None => {
            problems
                .push("relay: --mode is missing: give --mode=container or --mode=vm".to_owned());
            None
        }
        Some("vm") => Some(Mode::Vm),
        Some("container") => Some(Mode::Container),
        Some("host") => {
            problems.push("relay: --mode=host: this binary does not run host mode".to_owned());
            None
        }
        Some(other) => {
            problems.push(format!(
                "relay: --mode={other} is not a mode this binary runs: give container or vm"
            ));
            None
        }
    }
}

fn read_claim_addr(value: Option<String>, problems: &mut Vec<String>) -> Option<SocketAddr> {
    let Some(value) = value else {
        problems
            .push("relay: --claim-addr is missing: give --claim-addr=<address>:<port>".to_owned());
        return None;
    };
    let addr = claim_addr(&value);
    if addr.is_none() {
        problems.push(format!(
            "relay: --claim-addr={value} is not <address>:<port> with a port from 1 to 65535"
        ));
    }
    addr
}

/// An IPv4 address and port, or a bracketed IPv6 address and port, with a
/// port from 1 to 65535. A host name is not an address.
fn claim_addr(value: &str) -> Option<SocketAddr> {
    let addr: SocketAddr = value.parse().ok()?;
    if addr.port() == 0 {
        return None;
    }
    if let SocketAddr::V6(v6) = addr
        && (v6.scope_id() != 0 || v6.flowinfo() != 0)
    {
        return None;
    }
    Some(addr)
}

fn read_build_if(
    value: Option<String>,
    mode: Option<Mode>,
    problems: &mut Vec<String>,
) -> Option<String> {
    let Some(value) = value else {
        if let Some(mode) = mode {
            problems.push(format!(
                "relay: --build-if is missing: {} mode takes the build link's interface name",
                mode.name()
            ));
        }
        return None;
    };
    if interface_name(&value) {
        Some(value)
    } else {
        problems.push(format!(
            "relay: --build-if={value} is not an interface name"
        ));
        None
    }
}

/// A Linux interface name: 1 to 15 bytes, with no `/`, NUL or white space,
/// and not `.` or `..`.
fn interface_name(value: &str) -> bool {
    (1..=15).contains(&value.len())
        && value != "."
        && value != ".."
        && !value
            .chars()
            .any(|c| c == '/' || c == '\0' || c.is_whitespace())
}

fn read_token(value: Option<OsString>, problems: &mut Vec<String>) -> Option<String> {
    let Some(value) = value else {
        problems.push(format!(
            "relay: {TOKEN_VAR} is not set: the launcher gives the claim token in it"
        ));
        return None;
    };
    if value.is_empty() {
        problems.push(format!("relay: {TOKEN_VAR} is empty"));
        return None;
    }
    match value.into_string() {
        Ok(token) if b64token(&token) => Some(token),
        _ => {
            problems.push(format!(
                "relay: {TOKEN_VAR} holds characters a bearer token may not"
            ));
            None
        }
    }
}

/// RFC 6750's `b64token`: one or more of `A-Z a-z 0-9 - . _ ~ + /`, then
/// any number of `=`.
fn b64token(token: &str) -> bool {
    let body = token.trim_end_matches('=');
    !body.is_empty()
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str], token: Option<&str>) -> Result<Launch, Vec<String>> {
        parse(args.iter().map(OsString::from), token.map(OsString::from))
    }

    fn problems(args: &[&str], token: Option<&str>) -> Vec<String> {
        run(args, token).expect_err("the launch values were accepted")
    }

    const VM: [&str; 3] = ["--mode=vm", "--claim-addr=10.0.0.1:8301", "--build-if=eth1"];

    #[test]
    fn accepts_each_mode() {
        let launch = run(&VM, Some("t0k3n")).expect("vm refused");
        assert_eq!(
            launch,
            Launch {
                mode: Mode::Vm,
                claim_addr: "10.0.0.1:8301".parse().expect("address"),
                build_if: "eth1".to_owned(),
                token: "t0k3n".to_owned(),
            }
        );
        let launch = run(
            &[
                "--build-if=eth0",
                "--claim-addr=0.0.0.0:8301",
                "--mode=container",
            ],
            Some("a-b.c_d~e+f/g=="),
        )
        .expect("container refused");
        assert_eq!(launch.mode, Mode::Container);
        assert_eq!(launch.claim_addr, "0.0.0.0:8301".parse().expect("address"));
    }

    #[test]
    fn claim_addresses() {
        for good in ["127.0.0.1:1", "0.0.0.0:65535", "[::1]:8301", "[fe80::1]:80"] {
            let args = [
                "--mode=vm",
                &format!("--claim-addr={good}"),
                "--build-if=eth1",
            ];
            assert!(run(&args, Some("t")).is_ok(), "{good} refused");
        }
        for bad in [
            "",
            "localhost:8301",
            "10.0.0.1",
            "10.0.0.1:0",
            "10.0.0.1:65536",
            "::1:8301",
            "[fe80::1%2]:80",
            "10.0.0.1:8301x",
        ] {
            let args = [
                "--mode=vm",
                &format!("--claim-addr={bad}"),
                "--build-if=eth1",
            ];
            assert_eq!(
                problems(&args, Some("t")),
                [format!(
                    "relay: --claim-addr={bad} is not <address>:<port> with a port from 1 to 65535"
                )],
                "{bad}"
            );
        }
    }

    #[test]
    fn interface_names() {
        for good in ["e", "eth0", "a23456789012345", "br-1.2@x"] {
            let args = [
                "--mode=vm",
                "--claim-addr=10.0.0.1:1",
                &format!("--build-if={good}"),
            ];
            assert!(run(&args, Some("t")).is_ok(), "{good} refused");
        }
        for bad in [
            "",
            "a234567890123456",
            "a/b",
            "a b",
            "a\tb",
            ".",
            "..",
            "a\0b",
        ] {
            let args = [
                "--mode=vm",
                "--claim-addr=10.0.0.1:1",
                &format!("--build-if={bad}"),
            ];
            assert_eq!(
                problems(&args, Some("t")),
                [format!("relay: --build-if={bad} is not an interface name")],
                "{bad:?}"
            );
        }
    }

    #[test]
    fn modes_refused() {
        let args = ["--mode=host", "--claim-addr=10.0.0.1:1", "--build-if=eth1"];
        assert_eq!(
            problems(&args, Some("t")),
            ["relay: --mode=host: this binary does not run host mode"]
        );
        let args = ["--mode=VM", "--claim-addr=10.0.0.1:1", "--build-if=eth1"];
        assert_eq!(
            problems(&args, Some("t")),
            ["relay: --mode=VM is not a mode this binary runs: give container or vm"]
        );
        let args = ["--mode=", "--claim-addr=10.0.0.1:1", "--build-if=eth1"];
        assert_eq!(
            problems(&args, Some("t")),
            ["relay: --mode= is not a mode this binary runs: give container or vm"]
        );
    }

    #[test]
    fn nothing_given() {
        assert_eq!(
            problems(&[], None),
            [
                "relay: --mode is missing: give --mode=container or --mode=vm",
                "relay: --claim-addr is missing: give --claim-addr=<address>:<port>",
                "relay: WARDEN_CLAIM_TOKEN is not set: the launcher gives the claim token in it",
            ]
        );
    }

    #[test]
    fn build_if_missing_names_the_mode() {
        assert_eq!(
            problems(&["--mode=container", "--claim-addr=10.0.0.1:1"], Some("t")),
            ["relay: --build-if is missing: container mode takes the build link's interface name"]
        );
        assert_eq!(
            problems(&["--mode=vm", "--claim-addr=10.0.0.1:1"], Some("t")),
            ["relay: --build-if is missing: vm mode takes the build link's interface name"]
        );
    }

    #[test]
    fn argument_forms() {
        let mut args = VM.to_vec();
        args.extend([
            "-mode=vm",
            "-claim-addr",
            "--mode=vm",
            "--build-if",
            "--fd=3",
            "--fd=4",
            "--help",
            "--version",
            "positional",
            "-x",
        ]);
        assert_eq!(
            problems(&args, Some("t")),
            [
                "relay: -mode is not an argument: write --mode=<value>",
                "relay: -claim-addr is not an argument: write --claim-addr=<value>",
                "relay: --mode is given twice",
                "relay: --build-if is not an argument: write --build-if=<value>",
                "relay: --fd is taken in host mode only",
                "relay: unknown argument \"--help\"",
                "relay: unknown argument \"--version\"",
                "relay: unknown argument \"positional\"",
                "relay: unknown argument \"-x\"",
            ]
        );
    }

    #[test]
    fn tokens() {
        assert_eq!(
            problems(&VM, Some("")),
            ["relay: WARDEN_CLAIM_TOKEN is empty"]
        );
        for bad in ["a b", "=", "a=b", "tok\u{e9}n", "a,b", "a\nb"] {
            assert_eq!(
                problems(&VM, Some(bad)),
                ["relay: WARDEN_CLAIM_TOKEN holds characters a bearer token may not"],
                "{bad:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn not_utf8() {
        use std::os::unix::ffi::OsStringExt;
        let bad = OsString::from_vec(vec![b'-', b'-', 0xff]);
        let token = OsString::from_vec(vec![b't', 0xff]);
        let args = VM.iter().map(OsString::from).chain([bad]);
        assert_eq!(
            parse(args, Some(token)).expect_err("accepted"),
            [
                "relay: argument \"--\u{fffd}\" is not UTF-8",
                "relay: WARDEN_CLAIM_TOKEN holds characters a bearer token may not",
            ]
        );
    }
}
