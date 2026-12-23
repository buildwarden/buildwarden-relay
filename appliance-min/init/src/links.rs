//! The links: up, an address, a default route (rtnetlink).

use std::net::Ipv4Addr;

use crate::netlink::{ACK, Bytes, CREATE, EXCL, Netlink, REQUEST};

const NETLINK_ROUTE: isize = 0;
const RTM_NEWLINK: u16 = 16;
const RTM_NEWADDR: u16 = 20;
const RTM_NEWROUTE: u16 = 24;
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
    std::fs::read_to_string(format!("/sys/class/net/{name}/ifindex"))
        .ok()?
        .trim()
        .parse()
        .ok()
}

pub struct Links(Netlink);

impl Links {
    pub fn open() -> Result<Self, String> {
        Netlink::open(NETLINK_ROUTE)
            .map(Self)
            .map_err(|e| format!("the route netlink socket: {e}"))
    }

    /// Brings the interface up.
    pub fn up(&mut self, index: u32, name: &str) -> Result<(), String> {
        // ifinfomsg: family, pad, type, index, flags, change.
        let body = Bytes::default()
            .raw(&[0, 0, 0, 0])
            .raw(&index.to_ne_bytes())
            .raw(&IFF_UP.to_ne_bytes())
            .raw(&IFF_UP.to_ne_bytes());
        self.0
            .queue(RTM_NEWLINK, REQUEST | ACK, &body, &format!("bringing {name} up"));
        self.0.send()
    }

    /// Gives the interface `address`/`len`.
    pub fn address(&mut self, index: u32, name: &str, address: Ipv4Addr, len: u8) -> Result<(), String> {
        // ifaddrmsg: family, prefix length, flags, scope, index.
        let body = Bytes::default()
            .raw(&[AF_INET, len, 0, 0])
            .raw(&index.to_ne_bytes())
            .attr(IFA_LOCAL, &address.octets())
            .attr(IFA_ADDRESS, &address.octets());
        self.0.queue(
            RTM_NEWADDR,
            REQUEST | ACK | CREATE | EXCL,
            &body,
            &format!("addressing {name}"),
        );
        self.0.send()
    }

    /// Routes everything else through `gateway` on the interface.
    pub fn default_route(&mut self, index: u32, gateway: Ipv4Addr) -> Result<(), String> {
        // rtmsg: family, dst_len, src_len, tos, table, protocol, scope,
        // type, flags.
        let body = Bytes::default()
            .raw(&[AF_INET, 0, 0, 0, RT_TABLE_MAIN, RTPROT_BOOT, 0, RTN_UNICAST])
            .raw(&0u32.to_ne_bytes())
            .attr(RTA_GATEWAY, &gateway.octets())
            .attr(RTA_OIF, &index.to_ne_bytes());
        self.0.queue(
            RTM_NEWROUTE,
            REQUEST | ACK | CREATE | EXCL,
            &body,
            &format!("routing via {gateway}"),
        );
        self.0.send()
    }
}
