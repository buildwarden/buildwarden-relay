//! The links: up, an address, a default route, over route netlink.

use std::ffi::OsString;
use std::net::{Ipv4Addr, UdpSocket};
use std::time::{Duration, Instant};

use netlink_sys::protocols::NETLINK_ROUTE;
use nix::sys::socket::{self, sockopt};

use crate::netlink::{ACK, Bytes, CREATE, EXCL, Netlink, REQUEST};

const NEWLINK: u16 = 16;
const NEWADDR: u16 = 20;
const NEWROUTE: u16 = 24;
const AF_INET: u8 = 2;
const IFF_UP: u32 = 1;
const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;
const RTA_OIF: u16 = 4;
const RTA_GATEWAY: u16 = 5;
const RT_TABLE_MAIN: u8 = 254;
const RTPROT_BOOT: u8 = 3;
const RTN_UNICAST: u8 = 1;

/// How long a link may take until it sends. It takes milliseconds; the limit
/// is for one whose other end is down.
const READY: Duration = Duration::from_secs(20);

/// The index of the interface `name`, once the kernel has it.
pub fn index(name: &str) -> Option<u32> {
    let text = std::fs::read_to_string(format!("/sys/class/net/{name}/ifindex")).ok()?;
    text.trim().parse().ok()
}

/// The MAC address of the interface `name`.
pub fn mac(name: &str) -> Result<[u8; 6], String> {
    let path = format!("/sys/class/net/{name}/address");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("reading {path}: {e}"))?;
    parse_mac(text.trim()).ok_or_else(|| format!("{path} holds {text:?}, not a MAC address"))
}

/// Waits until the interface `name`, which is up, sends what it is given.
///
/// The kernel acknowledges a link as up before that. `virtio_net` reads its
/// carrier in a work item of its own, and until then the link has a queue
/// that drops every frame, of which the sender is told nothing.
///
/// # Errors
///
/// That it does not after [`READY`], and what it is still without.
pub fn ready(name: &str) -> Result<(), String> {
    awaited(name, READY, |file| {
        let path = format!("/sys/class/net/{name}/{file}");
        std::fs::read_to_string(&path)
            .map(|text| text.trim().to_owned())
            .map_err(|e| format!("reading {path}: {e}"))
    })
}

/// The discard port: what is sent there is a frame and nothing else.
const DISCARD: u16 = 9;

/// Sends one empty UDP datagram from `address` on the interface `name` to
/// `gateway`'s discard port. The kernel sends it only once it knows the
/// gateway's MAC, so it first asks for it by ARP, from `address`: that
/// request is what makes the address known on the link. Nothing answers the
/// datagram but, at most, an ICMP error the socket is gone for.
///
/// # Errors
///
/// That the socket cannot be opened or bound, or the kernel refuses to send.
pub fn announce(name: &str, address: Ipv4Addr, gateway: Ipv4Addr) -> Result<(), String> {
    let socket = UdpSocket::bind((address, 0))
        .map_err(|e| format!("binding a UDP socket to {address}: {e}"))?;
    // Bound to the interface too, so the datagram leaves on it whatever the
    // routes say.
    socket::setsockopt(&socket, sockopt::BindToDevice, &OsString::from(name)).map_err(|e| {
        format!(
            "binding a UDP socket to {name}: {}",
            std::io::Error::from(e)
        )
    })?;
    socket
        .send_to(&[], (gateway, DISCARD))
        .map(drop)
        .map_err(|e| format!("sending to {gateway}:{DISCARD}: {e}"))
}

fn awaited(
    name: &str,
    limit: Duration,
    mut read: impl FnMut(&str) -> Result<String, String>,
) -> Result<(), String> {
    let until = Instant::now() + limit;
    loop {
        // In this order. The kernel calls the state `up` and then, under the
        // lock that a read of the carrier takes, puts the sending queue in:
        // with the state up first, the queue is in once the carrier is read.
        // A carrier alone may be there before either.
        let state = read("operstate")?;
        let carrier = read("carrier")?;
        if state == "up" && carrier == "1" {
            return Ok(());
        }
        if Instant::now() >= until {
            return Err(format!(
                "{name} is up and cannot send after {} s: its carrier is {carrier} and its state {state}",
                limit.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn parse_mac(text: &str) -> Option<[u8; 6]> {
    let bytes: Option<Vec<u8>> = text
        .split(':')
        .map(|b| u8::from_str_radix(b, 16).ok())
        .collect();
    bytes?.try_into().ok()
}

pub struct Links(Netlink);

impl Links {
    pub fn open() -> Result<Self, String> {
        Netlink::open(NETLINK_ROUTE)
            .map(Self)
            .map_err(|e| format!("the route netlink socket: {e}"))
    }

    fn set(&mut self, kind: u16, flags: u16, body: &Bytes, what: &str) -> Result<(), String> {
        self.0.queue(kind, REQUEST | ACK | flags, body, what);
        self.0.send()
    }

    /// Brings the interface up.
    pub fn up(&mut self, index: u32, name: &str) -> Result<(), String> {
        // ifinfomsg: family, pad, type, index, flags, change.
        let body = Bytes::new()
            .raw(&[0; 4])
            .raw(&index.to_ne_bytes())
            .raw(&IFF_UP.to_ne_bytes())
            .raw(&IFF_UP.to_ne_bytes());
        self.set(NEWLINK, 0, &body, &format!("bringing {name} up"))
    }

    /// Gives the interface `address`/`len`.
    pub fn address(
        &mut self,
        index: u32,
        name: &str,
        address: Ipv4Addr,
        len: u8,
    ) -> Result<(), String> {
        // ifaddrmsg: family, prefix length, flags, scope, index.
        let body = Bytes::new()
            .raw(&[AF_INET, len, 0, 0])
            .raw(&index.to_ne_bytes())
            .attr(IFA_LOCAL, &address.octets())
            .attr(IFA_ADDRESS, &address.octets());
        self.set(
            NEWADDR,
            CREATE | EXCL,
            &body,
            &format!("addressing {name} as {address}/{len}"),
        )
    }

    /// Routes everything else through `gateway` on the interface.
    pub fn default_route(&mut self, index: u32, gateway: Ipv4Addr) -> Result<(), String> {
        // rtmsg: family, destination and source lengths, tos, table,
        // protocol, scope, type, flags.
        let body = Bytes::new()
            .raw(&[AF_INET, 0, 0, 0])
            .raw(&[RT_TABLE_MAIN, RTPROT_BOOT, 0, RTN_UNICAST])
            .raw(&[0; 4])
            .attr(RTA_GATEWAY, &gateway.octets())
            .attr(RTA_OIF, &index.to_ne_bytes());
        self.set(
            NEWROUTE,
            CREATE | EXCL,
            &body,
            &format!("routing via {gateway}"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Neither the carrier alone nor the state alone is a link that sends:
    /// each is there for a moment before the queue is.
    #[test]
    fn a_link_is_ready_once_its_state_and_its_carrier_are_up() {
        let mut reads = [
            ("operstate", "down"),
            ("carrier", "0"),
            ("operstate", "unknown"),
            ("carrier", "1"),
            ("operstate", "up"),
            ("carrier", "0"),
            ("operstate", "up"),
            ("carrier", "1"),
        ]
        .into_iter();
        let waited = awaited("eth1", READY, |file| {
            let (of, value) = reads.next().unwrap();
            assert_eq!(file, of);
            Ok(value.to_owned())
        });
        assert_eq!(waited, Ok(()));
        assert_eq!(reads.next(), None);
    }

    #[test]
    fn a_link_with_no_carrier_ends_the_wait_and_says_so() {
        let down = |file: &str| Ok(if file == "carrier" { "0" } else { "down" }.to_owned());
        assert_eq!(
            awaited("eth1", Duration::ZERO, down).unwrap_err(),
            "eth1 is up and cannot send after 0 s: its carrier is 0 and its state down"
        );
    }

    #[test]
    fn a_mac_address_is_six_bytes() {
        assert_eq!(
            parse_mac("52:54:00:0a:ff:02"),
            Some([0x52, 0x54, 0, 0x0a, 0xff, 2])
        );
        for not in [
            "",
            "52:54:00:0a:ff",
            "52:54:00:0a:ff:02:03",
            "52:54:00:0a:ff:zz",
        ] {
            assert_eq!(parse_mac(not), None, "{not}");
        }
    }
}
