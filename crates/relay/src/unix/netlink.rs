//! Route netlink, as vm mode uses it on its build interface (CLAIM-36 to
//! CLAIM-38): the IPv4 addresses and routes of every interface, an
//! address removed or added, and the interface brought up. Each request
//! blocks until the kernel has answered it.

use std::io;
use std::net::{IpAddr, Ipv4Addr};

use netlink_packet_core::{
    NLM_F_ACK, NLM_F_CREATE, NLM_F_DUMP, NLM_F_EXCL, NLM_F_REQUEST, NetlinkMessage, NetlinkPayload,
};
use netlink_packet_route::address::{AddressAttribute, AddressMessage};
use netlink_packet_route::link::{LinkFlags, LinkMessage};
use netlink_packet_route::route::{RouteAddress, RouteAttribute, RouteMessage};
use netlink_packet_route::{AddressFamily, RouteNetlinkMessage};
use netlink_sys::protocols::NETLINK_ROUTE;
use netlink_sys::{Socket, SocketAddr};

/// An IPv4 address on an interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Address {
    /// The interface's index.
    pub index: u32,
    /// The address.
    pub ip: Ipv4Addr,
    /// Its prefix length.
    pub len: u8,
}

/// An IPv4 route out of an interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Route {
    /// The interface it leaves by.
    pub index: u32,
    /// Its destination, `0.0.0.0` for a default route.
    pub destination: Ipv4Addr,
    /// The destination's prefix length.
    pub len: u8,
}

/// A route netlink socket.
pub struct Netlink {
    socket: Socket,
    sequence: u32,
}

impl Netlink {
    /// Opens one.
    ///
    /// # Errors
    ///
    /// Why it cannot be opened.
    pub fn open() -> Result<Self, String> {
        let fail = |e: io::Error| format!("route netlink: {e}");
        let mut socket = Socket::new(NETLINK_ROUTE).map_err(fail)?;
        socket.bind_auto().map_err(fail)?;
        socket.connect(&SocketAddr::new(0, 0)).map_err(fail)?;
        Ok(Self {
            socket,
            sequence: 0,
        })
    }

    /// Every interface's IPv4 addresses.
    ///
    /// # Errors
    ///
    /// The kernel's refusal, or a reply that cannot be read.
    pub fn addresses(&mut self) -> Result<Vec<Address>, String> {
        let mut message = AddressMessage::default();
        message.header.family = AddressFamily::Inet;
        let replies = self.request(
            RouteNetlinkMessage::GetAddress(message),
            NLM_F_REQUEST | NLM_F_DUMP,
        )?;
        Ok(replies
            .into_iter()
            .filter_map(|reply| match reply {
                RouteNetlinkMessage::NewAddress(m) => address_of(&m),
                _ => None,
            })
            .collect())
    }

    /// Every IPv4 route that leaves by an interface, in every table.
    ///
    /// # Errors
    ///
    /// The kernel's refusal, or a reply that cannot be read.
    pub fn routes(&mut self) -> Result<Vec<Route>, String> {
        let mut message = RouteMessage::default();
        message.header.address_family = AddressFamily::Inet;
        let replies = self.request(
            RouteNetlinkMessage::GetRoute(message),
            NLM_F_REQUEST | NLM_F_DUMP,
        )?;
        Ok(replies
            .into_iter()
            .filter_map(|reply| match reply {
                RouteNetlinkMessage::NewRoute(m) => route_of(&m),
                _ => None,
            })
            .collect())
    }

    /// Removes `address`.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    pub fn remove(&mut self, address: Address) -> Result<(), String> {
        let message = address_message(address);
        self.request(
            RouteNetlinkMessage::DelAddress(message),
            NLM_F_REQUEST | NLM_F_ACK,
        )
        .map(drop)
    }

    /// Adds `address`.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    pub fn add(&mut self, address: Address) -> Result<(), String> {
        let message = address_message(address);
        self.request(
            RouteNetlinkMessage::NewAddress(message),
            NLM_F_REQUEST | NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL,
        )
        .map(drop)
    }

    /// Brings interface `index` up.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    pub fn up(&mut self, index: u32) -> Result<(), String> {
        let mut message = LinkMessage::default();
        message.header.index = index;
        message.header.flags = LinkFlags::Up;
        message.header.change_mask = LinkFlags::Up;
        self.request(
            RouteNetlinkMessage::SetLink(message),
            NLM_F_REQUEST | NLM_F_ACK,
        )
        .map(drop)
    }

    /// Sends `message` with `flags` and reads its replies to their end: a
    /// dump's messages, or none after an acknowledgement.
    fn request(
        &mut self,
        message: RouteNetlinkMessage,
        flags: u16,
    ) -> Result<Vec<RouteNetlinkMessage>, String> {
        self.sequence = self.sequence.wrapping_add(1);
        let mut request = NetlinkMessage::from(message);
        request.header.flags = flags;
        request.header.sequence_number = self.sequence;
        request.finalize();
        let mut bytes = vec![0; request.buffer_len()];
        request.serialize(&mut bytes);
        self.socket
            .send(&bytes, 0)
            .map_err(|e| format!("route netlink: {e}"))?;
        let mut out = Vec::new();
        loop {
            let (bytes, _) = self
                .socket
                .recv_from_full()
                .map_err(|e| format!("route netlink: {e}"))?;
            let mut at = 0;
            while at < bytes.len() {
                let reply = NetlinkMessage::<RouteNetlinkMessage>::deserialize(&bytes[at..])
                    .map_err(|e| format!("route netlink: a reply cannot be read: {e}"))?;
                let length = usize::try_from(reply.header.length).unwrap_or(usize::MAX);
                if length == 0 {
                    return Err("route netlink: a reply of length 0".into());
                }
                // Each message is aligned to 4 bytes.
                at = at.saturating_add(length.saturating_add(3) & !3);
                if reply.header.sequence_number != self.sequence {
                    continue;
                }
                match reply.payload {
                    NetlinkPayload::Done(_) => return Ok(out),
                    NetlinkPayload::Error(e) => {
                        return match e.code {
                            None => Ok(out),
                            Some(code) => Err(format!(
                                "route netlink: {}",
                                io::Error::from_raw_os_error(code.get().saturating_neg())
                            )),
                        };
                    }
                    NetlinkPayload::InnerMessage(m) => out.push(m),
                    _ => {}
                }
            }
        }
    }
}

fn address_message(address: Address) -> AddressMessage {
    let mut message = AddressMessage::default();
    message.header.family = AddressFamily::Inet;
    message.header.index = address.index;
    message.header.prefix_len = address.len;
    let ip = IpAddr::V4(address.ip);
    message.attributes.push(AddressAttribute::Local(ip));
    message.attributes.push(AddressAttribute::Address(ip));
    message
}

/// An IPv4 address message's interface, local address and length.
fn address_of(message: &AddressMessage) -> Option<Address> {
    let local = message.attributes.iter().find_map(|a| match a {
        AddressAttribute::Local(IpAddr::V4(v4)) => Some(*v4),
        _ => None,
    });
    let address = local.or_else(|| {
        message.attributes.iter().find_map(|a| match a {
            AddressAttribute::Address(IpAddr::V4(v4)) => Some(*v4),
            _ => None,
        })
    })?;
    Some(Address {
        index: message.header.index,
        ip: address,
        len: message.header.prefix_len,
    })
}

/// An IPv4 route message's interface, destination and length; none for a
/// route that leaves by no interface.
fn route_of(message: &RouteMessage) -> Option<Route> {
    let index = message.attributes.iter().find_map(|a| match a {
        RouteAttribute::Oif(index) => Some(*index),
        _ => None,
    })?;
    let destination = message
        .attributes
        .iter()
        .find_map(|a| match a {
            RouteAttribute::Destination(RouteAddress::Inet(v4)) => Some(*v4),
            _ => None,
        })
        .unwrap_or(Ipv4Addr::UNSPECIFIED);
    Some(Route {
        index,
        destination,
        len: message.header.destination_prefix_length,
    })
}
