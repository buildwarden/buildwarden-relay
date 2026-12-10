//! DNS on the build link (`relay-guest-api` GUEST-12 to GUEST-16), the
//! message handling with no I/O: what to do with a query from the build,
//! the reserved names' answers (GUEST-13, GUEST-14; N23), the SERVFAIL when
//! no resolver answers (GUEST-16), and the relay's own lookups of upstream
//! hosts (GUEST-45). Forwarding, its 5 s per resolver and the retry over
//! TCP of a truncated answer (O1) are the server's, over these.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::guest::reserved;

/// Record type A.
pub const TYPE_A: u16 = 1;
/// Record type AAAA.
pub const TYPE_AAAA: u16 = 28;

const HEADER: usize = 12;
const FORMERR: u8 = 1;
const SERVFAIL: u8 = 2;
const NOTIMP: u8 = 4;

/// What the relay does with a message the build sent to port 53.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Answer it with these bytes.
    Reply(Vec<u8>),
    /// Forward it to the upstream resolvers, in order (GUEST-15).
    Forward,
    /// Drop it: it is not a query.
    Drop,
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*bytes.get(at)?, *bytes.get(at + 1)?]))
}

/// Reads the name at `at`, following compression pointers forward of the
/// header at most 64 times: the name's labels, lower-cased as given, and
/// the offset after the name where it starts.
fn read_name(msg: &[u8], mut at: usize) -> Option<(Vec<Vec<u8>>, usize)> {
    let mut labels = Vec::new();
    let mut end = None;
    let mut total = 0usize;
    for _ in 0..64 {
        let len = *msg.get(at)?;
        match len {
            0 => return Some((labels, end.unwrap_or(at + 1))),
            1..=63 => {
                let label = msg.get(at + 1..at + 1 + usize::from(len))?;
                total += label.len() + 1;
                if total > 255 {
                    return None;
                }
                labels.push(label.to_vec());
                at += 1 + usize::from(len);
            }
            0xc0..=0xff => {
                let target = usize::from(u16_at(msg, at)? & 0x3fff);
                end.get_or_insert(at + 2);
                if target < HEADER {
                    return None;
                }
                at = target;
            }
            _ => return None,
        }
    }
    None
}

/// The header of a reply to `query`: its ID, QR set, its opcode, RD and CD
/// kept, `rcode`, and the counts given.
fn reply_header(query: &[u8], rcode: u8, qdcount: u16, ancount: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER);
    out.extend_from_slice(&query[..2]);
    out.push(0x80 | (query[2] & 0x79));
    out.push((query[3] & 0x10) | rcode);
    for count in [qdcount, ancount, 0, 0] {
        out.extend_from_slice(&count.to_be_bytes());
    }
    out
}

/// What to do with `query`, a message the build sent; `relay` is the
/// relay's address, which the reserved names' A records hold.
#[must_use]
pub fn handle(query: &[u8], relay: Ipv4Addr) -> Action {
    if query.len() < HEADER || query[2] & 0x80 != 0 {
        return Action::Drop;
    }
    let opcode = (query[2] >> 3) & 0x0f;
    if opcode != 0 {
        return Action::Reply(reply_header(query, NOTIMP, 0, 0));
    }
    let (Some(1), Some(0), Some(0)) = (u16_at(query, 4), u16_at(query, 6), u16_at(query, 8)) else {
        return Action::Reply(reply_header(query, FORMERR, 0, 0));
    };
    let Some((labels, after)) = read_name(query, HEADER) else {
        return Action::Reply(reply_header(query, FORMERR, 0, 0));
    };
    let (Some(qtype), Some(_class)) = (u16_at(query, after), u16_at(query, after + 2)) else {
        return Action::Reply(reply_header(query, FORMERR, 0, 0));
    };
    let question = &query[HEADER..after + 4];
    let is_reserved = match labels.as_slice() {
        [label] => std::str::from_utf8(label).ok().and_then(reserved).is_some(),
        _ => false,
    };
    if !is_reserved {
        return Action::Forward;
    }
    let answers = u16::from(qtype == TYPE_A);
    let mut out = reply_header(query, 0, 1, answers);
    out.extend_from_slice(question);
    if qtype == TYPE_A {
        // The question's name by pointer, A, IN, TTL 0, the address.
        out.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 0, 0, 4]);
        out.extend_from_slice(&relay.octets());
    }
    Action::Reply(out)
}

/// The SERVFAIL reply to `query` when no resolver answered (GUEST-16), its
/// question kept when it has one.
#[must_use]
pub fn servfail(query: &[u8]) -> Vec<u8> {
    let question = read_name(query, HEADER)
        .filter(|_| u16_at(query, 4) == Some(1))
        .and_then(|(_, after)| query.get(HEADER..after + 4));
    let mut out = reply_header(query, SERVFAIL, u16::from(question.is_some()), 0);
    out.extend_from_slice(question.unwrap_or_default());
    out
}

/// A resolver's answer as the build gets it: with the build's query's ID.
#[must_use]
pub fn with_id(answer: &[u8], query: &[u8]) -> Vec<u8> {
    let mut out = answer.to_vec();
    if out.len() >= 2 && query.len() >= 2 {
        out[..2].copy_from_slice(&query[..2]);
    }
    out
}

/// Whether an answer over UDP is truncated (TC), so that it is asked again
/// over TCP (O1).
#[must_use]
pub fn truncated(answer: &[u8]) -> bool {
    answer.get(2).is_some_and(|flags| flags & 0x02 != 0)
}

/// The relay's own query for `name` of `qtype`, with ID `id` and RD set.
///
/// # Errors
///
/// When `name` is not a host name DNS can carry.
pub fn query(id: u16, name: &str, qtype: u16) -> Result<Vec<u8>, String> {
    let mut out = id.to_be_bytes().to_vec();
    out.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    let name = name.strip_suffix('.').unwrap_or(name);
    if name.is_empty() || name.len() > 253 {
        return Err(format!("\"{name}\" is not a host name"));
    }
    for label in name.split('.') {
        let len = u8::try_from(label.len())
            .ok()
            .filter(|&l| (1..=63).contains(&l))
            .ok_or_else(|| format!("\"{name}\" is not a host name"))?;
        out.push(len);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    out.extend_from_slice(&qtype.to_be_bytes());
    out.extend_from_slice(&[0, 1]);
    Ok(out)
}

/// The addresses of `qtype` an answer to the relay's query `query` gives.
///
/// # Errors
///
/// When the answer is not one to the query (another ID or question), is
/// malformed, or its response code is not NOERROR.
pub fn addresses(answer: &[u8], query: &[u8]) -> Result<Vec<IpAddr>, String> {
    let malformed = || "a malformed DNS answer".to_owned();
    if answer.len() < HEADER || answer[..2] != query[..2] || answer[2] & 0x80 == 0 {
        return Err("not an answer to the query".into());
    }
    let rcode = answer[3] & 0x0f;
    if rcode != 0 {
        return Err(format!("the resolver answered with response code {rcode}"));
    }
    let (Some(qdcount), Some(ancount)) = (u16_at(answer, 4), u16_at(answer, 6)) else {
        return Err(malformed());
    };
    let (_, q_after) = read_name(query, HEADER).ok_or_else(malformed)?;
    let question = &query[HEADER..q_after + 4];
    if qdcount != 1 || answer.get(HEADER..HEADER + question.len()) != Some(question) {
        return Err("the answer is to another question".into());
    }
    let qtype = u16_at(question, question.len() - 4).ok_or_else(malformed)?;
    let mut at = HEADER + question.len();
    let mut out = Vec::new();
    for _ in 0..ancount {
        let (_, after) = read_name(answer, at).ok_or_else(malformed)?;
        let (Some(rtype), Some(class), Some(len)) = (
            u16_at(answer, after),
            u16_at(answer, after + 2),
            u16_at(answer, after + 8),
        ) else {
            return Err(malformed());
        };
        let data = answer
            .get(after + 10..after + 10 + usize::from(len))
            .ok_or_else(malformed)?;
        if class == 1 && rtype == qtype {
            match (rtype, <[u8; 4]>::try_from(data), <[u8; 16]>::try_from(data)) {
                (TYPE_A, Ok(v4), _) => out.push(IpAddr::V4(Ipv4Addr::from(v4))),
                (TYPE_AAAA, _, Ok(v6)) => out.push(IpAddr::V6(Ipv6Addr::from(v6))),
                _ => return Err(malformed()),
            }
        }
        at = after + 10 + usize::from(len);
    }
    Ok(out)
}

pub mod resolver;

#[cfg(test)]
mod tests;
