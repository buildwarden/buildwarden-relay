//! The address lease (`relay-guest-api` GUEST-8 to GUEST-11) as a pure
//! function: one BOOTP request in, the one reply out or none. The relay
//! keeps no lease state: every DISCOVER gets the same OFFER and every
//! REQUEST the same ACK, of the link's guest address (GUEST-10).

use std::net::Ipv4Addr;

use crate::claim::BuildLink;

/// The BOOTP fixed header's length.
const FIXED: usize = 236;

/// The DHCP magic cookie, 99.130.83.99.
const COOKIE: [u8; 4] = [99, 130, 83, 99];

/// The length of every reply, padded as the Go relay pads it.
pub const REPLY_LEN: usize = 300;

/// The lease time: infinite (RFC 2131, section 3.3).
const INFINITE: [u8; 4] = [0xff; 4];

/// The DHCP message type of `options` (after the cookie): option 53's
/// value, `None` when an option is truncated or 53 is missing.
fn message_type(mut options: &[u8]) -> Option<u8> {
    let mut found = None;
    while let Some((&code, rest)) = options.split_first() {
        match code {
            255 => return found,
            0 => {
                options = rest;
                continue;
            }
            _ => {}
        }
        let (&len, rest) = rest.split_first()?;
        let (value, rest) = rest.split_at_checked(usize::from(len))?;
        if code == 53 {
            found = Some(*value.first()?);
        }
        options = rest;
    }
    found
}

/// The reply to `request`, a UDP payload received on port 67, for the
/// link `link`: an OFFER to a DISCOVER, an ACK to a REQUEST, sent from the
/// relay's address to 255.255.255.255 port 68 (GUEST-8). `None` for every
/// other message (GUEST-11).
#[must_use]
pub fn reply(request: &[u8], link: &BuildLink) -> Option<Vec<u8>> {
    if request.len() < FIXED + COOKIE.len() || request[0] != 1 {
        return None;
    }
    if request[FIXED..FIXED + 4] != COOKIE {
        return None;
    }
    let kind = match message_type(&request[FIXED + 4..])? {
        1 => 2, // DISCOVER: OFFER
        3 => 5, // REQUEST: ACK
        _ => return None,
    };
    let mask = Ipv4Addr::from(u32::MAX.checked_shl(32 - u32::from(link.len)).unwrap_or(0));
    let relay = link.relay.octets();
    let mut out = vec![0u8; REPLY_LEN];
    out[..3].copy_from_slice(&[2, 1, 6]);
    out[4..8].copy_from_slice(&request[4..8]);
    out[16..20].copy_from_slice(&link.guest.octets());
    out[20..24].copy_from_slice(&relay);
    out[28..34].copy_from_slice(&request[28..34]);
    let mut at = FIXED;
    let mut put = |bytes: &[u8]| {
        out[at..at + bytes.len()].copy_from_slice(bytes);
        at += bytes.len();
    };
    put(&COOKIE);
    for (code, value) in [
        (53, &[kind][..]),
        (54, &relay[..]),
        (51, &INFINITE[..]),
        (1, &mask.octets()[..]),
        (3, &relay[..]),
        (6, &relay[..]),
    ] {
        put(&[code, u8::try_from(value.len()).unwrap_or(0)]);
        put(value);
    }
    put(&[255]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::{REPLY_LEN, reply};
    use crate::claim::BuildLink;

    fn link() -> BuildLink {
        BuildLink {
            network: Ipv4Addr::new(10, 100, 0, 0),
            len: 30,
            relay: Ipv4Addr::new(10, 100, 0, 1),
            guest: Ipv4Addr::new(10, 100, 0, 2),
        }
    }

    fn request(options: &[u8]) -> Vec<u8> {
        let mut r = vec![0u8; 236];
        r[0] = 1;
        r[4..8].copy_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
        r[12..16].copy_from_slice(&[192, 0, 2, 9]);
        r[28..34].copy_from_slice(&[2, 0, 0, 0, 0, 7]);
        r.extend_from_slice(&[99, 130, 83, 99]);
        r.extend_from_slice(options);
        r
    }

    #[test]
    fn offers_and_acks_the_guest_address() {
        for (asked, answered) in [(1, 2), (3, 5)] {
            // A requested address and a client id change nothing.
            let req = request(&[0, 53, 1, asked, 50, 4, 10, 100, 0, 3, 61, 2, 1, 2, 255]);
            let rep = reply(&req, &link()).unwrap();
            assert_eq!(rep.len(), REPLY_LEN);
            assert_eq!(rep[..3], [2, 1, 6]);
            assert_eq!(rep[4..8], [0xde, 0xad, 0xbe, 0xef]);
            assert_eq!(rep[12..16], [0; 4], "ciaddr");
            assert_eq!(rep[16..20], [10, 100, 0, 2]);
            assert_eq!(rep[20..24], [10, 100, 0, 1]);
            assert_eq!(rep[28..34], [2, 0, 0, 0, 0, 7]);
            assert_eq!(
                rep[236..275],
                [
                    99, 130, 83, 99, 53, 1, answered, 54, 4, 10, 100, 0, 1, 51, 4, 255, 255, 255,
                    255, 1, 4, 255, 255, 255, 252, 3, 4, 10, 100, 0, 1, 6, 4, 10, 100, 0, 1, 255,
                    0
                ]
            );
        }
    }

    #[test]
    fn answers_nothing_else() {
        for options in [
            &[53, 1, 4, 255][..],
            &[53, 1, 7, 255],
            &[53, 1, 8, 255],
            &[53, 1, 2, 255],
            &[50, 4, 10, 100, 0, 3, 255],
            &[53, 1],
            &[53],
            &[50, 9, 1, 255],
        ] {
            assert_eq!(reply(&request(options), &link()), None, "{options:?}");
        }
        let mut reply_op = request(&[53, 1, 1, 255]);
        reply_op[0] = 2;
        assert_eq!(reply(&reply_op, &link()), None);
        let mut no_cookie = request(&[53, 1, 1, 255]);
        no_cookie[236] = 0;
        assert_eq!(reply(&no_cookie, &link()), None);
        assert_eq!(reply(&request(&[])[..239], &link()), None);
        // Options that run to the end without 255 are still read.
        assert!(reply(&request(&[53, 1, 1]), &link()).is_some());
    }
}
