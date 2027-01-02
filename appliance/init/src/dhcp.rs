//! DHCP's messages (RFC 2131), as the init sends and reads them: a DISCOVER
//! and a REQUEST out, an OFFER, an ACK or a NAK in. A reply comes from the
//! operator's upstream network, before the relay runs: it is read with every
//! length checked, only when it answers this transaction and this MAC
//! address, and for four values, the address, its mask, the router and the
//! server.

use std::net::Ipv4Addr;

/// The BOOTP fixed header's length, up to the cookie.
const FIXED: usize = 236;
const COOKIE: [u8; 4] = [99, 130, 83, 99];
/// The least a BOOTP message is, which some servers and switches hold to.
const LEAST: usize = 300;

const BOOTREQUEST: u8 = 1;
const BOOTREPLY: u8 = 2;
const ETHERNET: u8 = 1;
/// The reply is to come to the broadcast address: the link has no address
/// yet for the kernel to take a unicast one at.
const BROADCAST: [u8; 2] = [0x80, 0];

const SUBNET_MASK: u8 = 1;
const ROUTER: u8 = 3;
const REQUESTED_ADDRESS: u8 = 50;
const MESSAGE_TYPE: u8 = 53;
const SERVER_IDENTIFIER: u8 = 54;
const PARAMETER_LIST: u8 = 55;
const END: u8 = 255;

/// One exchange with a server: every message of it carries both.
#[derive(Clone, Copy, Debug)]
pub struct Transaction {
    /// Its number, drawn at random.
    pub id: [u8; 4],
    /// The link's MAC address.
    pub mac: [u8; 6],
}

/// What a server's reply is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// An address is offered.
    Offer,
    /// The address is leased.
    Ack,
    /// The address is refused.
    Nak,
}

/// A server's reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reply {
    /// What it is.
    pub kind: Kind,
    /// The address it gives, `0.0.0.0` in a NAK.
    pub address: Ipv4Addr,
    /// The server it comes from.
    pub server: Ipv4Addr,
    /// The address's prefix length, where the reply has a mask.
    pub prefix: Option<u8>,
    /// The first router, where the reply names one.
    pub router: Option<Ipv4Addr>,
}

impl Transaction {
    /// The DISCOVER, which asks any server for an offer.
    #[must_use]
    pub fn discover(&self) -> Vec<u8> {
        self.message(&[&[MESSAGE_TYPE, 1, 1]])
    }

    /// The REQUEST of what `offer` offers.
    #[must_use]
    pub fn request(&self, offer: &Reply) -> Vec<u8> {
        self.message(&[
            &[MESSAGE_TYPE, 1, 3],
            &[REQUESTED_ADDRESS, 4],
            &offer.address.octets(),
            &[SERVER_IDENTIFIER, 4],
            &offer.server.octets(),
        ])
    }

    fn message(&self, options: &[&[u8]]) -> Vec<u8> {
        let mut m = vec![BOOTREQUEST, ETHERNET, 6, 0];
        m.extend_from_slice(&self.id);
        m.extend_from_slice(&[0, 0]);
        m.extend_from_slice(&BROADCAST);
        // ciaddr, yiaddr, siaddr and giaddr: none.
        m.resize(28, 0);
        m.extend_from_slice(&self.mac);
        m.resize(FIXED, 0);
        m.extend_from_slice(&COOKIE);
        for option in options {
            m.extend_from_slice(option);
        }
        m.extend_from_slice(&[PARAMETER_LIST, 2, SUBNET_MASK, ROUTER, END]);
        m.resize(m.len().max(LEAST), 0);
        m
    }

    /// Reads a server's reply to this transaction. `None` for anything else:
    /// another transaction's or another MAC address's, a message that is
    /// truncated or malformed, one that names no server, and an OFFER or an
    /// ACK of an address no host can have.
    #[must_use]
    pub fn reply(&self, m: &[u8]) -> Option<Reply> {
        let ours = m.get(..3)? == [BOOTREPLY, ETHERNET, 6]
            && m.get(4..8)? == self.id
            && m.get(28..34)? == self.mac
            && m.get(FIXED..FIXED + 4)? == COOKIE;
        if !ours {
            return None;
        }
        let address = Ipv4Addr::from(<[u8; 4]>::try_from(m.get(16..20)?).ok()?);
        let (mut kind, mut server, mut prefix, mut router) = (None, None, None, None);
        let mut options = m.get(FIXED + 4..)?;
        loop {
            let (&code, rest) = options.split_first()?;
            match code {
                END => break,
                0 => {
                    options = rest;
                    continue;
                }
                _ => {}
            }
            let (&len, rest) = rest.split_first()?;
            let (value, rest) = rest.split_at_checked(usize::from(len))?;
            options = rest;
            match code {
                MESSAGE_TYPE => {
                    kind = Some(match value {
                        [2] => Kind::Offer,
                        [5] => Kind::Ack,
                        [6] => Kind::Nak,
                        _ => return None,
                    });
                }
                SERVER_IDENTIFIER => {
                    server = Some(Ipv4Addr::from(<[u8; 4]>::try_from(value).ok()?));
                }
                SUBNET_MASK => {
                    let mask = u32::from_be_bytes(value.try_into().ok()?);
                    // Ones, then zeros, and not all zeros.
                    if mask == 0 || mask.leading_ones() + mask.trailing_zeros() != 32 {
                        return None;
                    }
                    prefix = Some(u8::try_from(mask.leading_ones()).ok()?);
                }
                ROUTER => router = Some(Ipv4Addr::from(*value.first_chunk::<4>()?)),
                _ => {}
            }
        }
        let kind = kind?;
        let host = !(address.is_unspecified()
            || address.is_loopback()
            || address.is_multicast()
            || address.is_broadcast());
        (kind == Kind::Nak || host).then_some(Reply {
            kind,
            address,
            server: server?,
            prefix,
            router,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const US: Transaction = Transaction {
        id: [1, 2, 3, 4],
        mac: [0x52, 0x54, 0, 0, 0, 2],
    };
    const ADDRESS: [u8; 4] = [10, 0, 2, 15];
    const TYPE: [u8; 3] = [MESSAGE_TYPE, 1, 5];
    const SERVER: [u8; 6] = [SERVER_IDENTIFIER, 4, 10, 0, 2, 2];
    const MASK: [u8; 6] = [SUBNET_MASK, 4, 255, 255, 255, 0];
    const ROUTERS: [u8; 10] = [ROUTER, 8, 10, 0, 2, 2, 10, 0, 2, 3];

    fn reply(options: &[&[u8]]) -> Vec<u8> {
        let mut m = US.message(&[]);
        m[0] = BOOTREPLY;
        m[16..20].copy_from_slice(&ADDRESS);
        m.truncate(FIXED + 4);
        for option in options {
            m.extend_from_slice(option);
        }
        m.push(END);
        m
    }

    #[test]
    fn an_ack_gives_its_address_mask_first_router_and_server() {
        // Padding and an option the init does not use are passed over.
        let m = reply(&[
            &[0, 0],
            &TYPE,
            &[51, 4, 0, 0, 0, 60],
            &SERVER,
            &MASK,
            &ROUTERS,
        ]);
        assert_eq!(
            US.reply(&m),
            Some(Reply {
                kind: Kind::Ack,
                address: ADDRESS.into(),
                server: Ipv4Addr::new(10, 0, 2, 2),
                prefix: Some(24),
                router: Some(Ipv4Addr::new(10, 0, 2, 2)),
            })
        );
    }

    /// A lease with no mask or no router is read as what it is, so that the
    /// boot can stop and say which is missing.
    #[test]
    fn a_reply_without_a_mask_or_a_router_says_so() {
        let got = US.reply(&reply(&[&TYPE, &SERVER, &ROUTERS])).unwrap();
        assert_eq!((got.prefix, got.router.is_some()), (None, true));
        let got = US.reply(&reply(&[&TYPE, &SERVER, &MASK])).unwrap();
        assert_eq!((got.prefix, got.router), (Some(24), None));
    }

    #[test]
    fn a_nak_is_read_without_an_address() {
        let mut m = reply(&[&[MESSAGE_TYPE, 1, 6], &SERVER]);
        m[16..20].fill(0);
        assert_eq!(US.reply(&m).unwrap().kind, Kind::Nak);
    }

    #[test]
    fn a_reply_to_someone_else_is_not_ours() {
        let whole = reply(&[&TYPE, &SERVER, &MASK, &ROUTERS]);
        assert!(US.reply(&whole).is_some());
        // The operation, the hardware type and length, the transaction, the
        // MAC address and the cookie, a byte of each changed.
        for at in [0, 1, 2, 4, 7, 28, 33, FIXED] {
            let mut m = whole.clone();
            m[at] ^= 0x10;
            assert_eq!(US.reply(&m), None, "byte {at}");
        }
    }

    /// Cut at every length, a reply is none: no read runs past its end, and
    /// one that lost its last option is not taken for one that had none.
    #[test]
    fn a_truncated_reply_is_none() {
        let whole = reply(&[&TYPE, &SERVER, &MASK, &ROUTERS]);
        for len in 0..whole.len() {
            assert_eq!(US.reply(&whole[..len]), None, "{len} bytes");
        }
    }

    #[test]
    fn a_malformed_reply_is_none() {
        let not: [&[&[u8]]; 9] = [
            &[&SERVER, &MASK],                                    // no type
            &[&[MESSAGE_TYPE, 1, 1], &SERVER],                    // a client's
            &[&[MESSAGE_TYPE, 0], &SERVER],                       // an empty type
            &[&TYPE, &MASK],                                      // no server
            &[&TYPE, &[SERVER_IDENTIFIER, 2, 10, 0]],             // a short one
            &[&TYPE, &SERVER, &[SUBNET_MASK, 4, 255, 0, 255, 0]], // no mask
            &[&TYPE, &SERVER, &[SUBNET_MASK, 4, 0, 0, 0, 0]],     // every address
            &[&TYPE, &SERVER, &[ROUTER, 2, 10, 0]],               // a short one
            &[&TYPE, &SERVER, &[ROUTER, 200, 10, 0, 2, 2]],       // past the end
        ];
        for options in not {
            assert_eq!(US.reply(&reply(options)), None, "{options:?}");
        }
        for address in [[0, 0, 0, 0], [127, 0, 0, 1], [224, 0, 0, 1], [255; 4]] {
            let mut m = reply(&[&TYPE, &SERVER, &MASK, &ROUTERS]);
            m[16..20].copy_from_slice(&address);
            assert_eq!(US.reply(&m), None, "{address:?}");
        }
    }

    #[test]
    fn a_request_asks_the_server_for_what_it_offered() {
        let offer = US.reply(&reply(&[&TYPE, &SERVER])).unwrap();
        let m = US.request(&offer);
        assert_eq!(m.len(), LEAST);
        assert_eq!((&m[4..8], &m[10..12]), (&US.id[..], &BROADCAST[..]));
        assert_eq!(&m[28..34], &US.mac);
        assert_eq!(
            &m[FIXED + 4..][..15],
            [53, 1, 3, 50, 4, 10, 0, 2, 15, 54, 4, 10, 0, 2, 2]
        );
        assert_eq!(
            &US.discover()[FIXED + 4..][..8],
            [53, 1, 1, 55, 2, 1, 3, 255]
        );
    }
}
