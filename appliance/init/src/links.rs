//! The links: up, an address, a default route, over route netlink.

use std::net::Ipv4Addr;

use netlink_sys::protocols::NETLINK_ROUTE;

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
