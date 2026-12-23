//! Netlink messages, written by hand: the few this init sends are fixed in
//! shape, and no library is needed to lay them out.

use std::io;

use netlink_sys::{Socket, SocketAddr};

pub const REQUEST: u16 = 0x1;
pub const ACK: u16 = 0x4;
pub const EXCL: u16 = 0x200;
pub const CREATE: u16 = 0x400;
pub const APPEND: u16 = 0x800;
const NLMSG_ERROR: u16 = 2;
/// Set on an attribute that holds attributes.
const NESTED: u16 = 0x8000;

/// A buffer of attributes, or of a message's body.
#[derive(Default)]
pub struct Bytes(pub Vec<u8>);

impl Bytes {
    pub fn raw(mut self, bytes: &[u8]) -> Self {
        self.0.extend_from_slice(bytes);
        self
    }

    /// An attribute: its length, type and value, padded to four bytes.
    pub fn attr(mut self, kind: u16, value: &[u8]) -> Self {
        let len = u16::try_from(4 + value.len()).unwrap_or(u16::MAX);
        self.0.extend_from_slice(&len.to_ne_bytes());
        self.0.extend_from_slice(&kind.to_ne_bytes());
        self.0.extend_from_slice(value);
        self.0.resize(self.0.len().next_multiple_of(4), 0);
        self
    }

    /// An attribute that holds `inner`'s attributes.
    pub fn nest(self, kind: u16, inner: Bytes) -> Self {
        self.attr(kind | NESTED, &inner.0)
    }

    /// A string attribute, with its terminating zero.
    pub fn string(self, kind: u16, value: &str) -> Self {
        let mut bytes = value.as_bytes().to_vec();
        bytes.push(0);
        self.attr(kind, &bytes)
    }

    /// A 32-bit attribute in network byte order, as nftables takes them.
    pub fn be32(self, kind: u16, value: u32) -> Self {
        self.attr(kind, &value.to_be_bytes())
    }
}

/// A netlink socket of one protocol, and the messages queued on it.
pub struct Netlink {
    socket: Socket,
    seq: u32,
    queued: Vec<u8>,
    /// The sequence numbers that will be acknowledged, each with what the
    /// message does, for the line that says which one the kernel refused.
    awaited: Vec<(u32, String)>,
}

impl Netlink {
    pub fn open(protocol: isize) -> io::Result<Self> {
        let mut socket = Socket::new(protocol)?;
        socket.bind_auto()?;
        socket.connect(&SocketAddr::new(0, 0))?;
        Ok(Self {
            socket,
            seq: 0,
            queued: Vec::new(),
            awaited: Vec::new(),
        })
    }

    /// Queues a message of `kind` with `flags` and `body`; `what` names it
    /// if it is acknowledged ([`ACK`]).
    pub fn queue(&mut self, kind: u16, flags: u16, body: &Bytes, what: &str) {
        self.seq += 1;
        let len = u32::try_from(16 + body.0.len()).unwrap_or(u32::MAX);
        self.queued.extend_from_slice(&len.to_ne_bytes());
        self.queued.extend_from_slice(&kind.to_ne_bytes());
        self.queued.extend_from_slice(&flags.to_ne_bytes());
        self.queued.extend_from_slice(&self.seq.to_ne_bytes());
        self.queued.extend_from_slice(&0u32.to_ne_bytes());
        self.queued.extend_from_slice(&body.0);
        self.queued.resize(self.queued.len().next_multiple_of(4), 0);
        if flags & ACK != 0 {
            self.awaited.push((self.seq, what.to_owned()));
        }
    }

    /// Sends what is queued as one datagram, and reads the kernel's answer
    /// to every acknowledged message.
    ///
    /// # Errors
    ///
    /// The first message the kernel refused, and why.
    pub fn send(&mut self) -> Result<(), String> {
        let queued = std::mem::take(&mut self.queued);
        let mut awaited = std::mem::take(&mut self.awaited);
        self.socket
            .send(&queued, 0)
            .map_err(|e| format!("netlink send: {e}"))?;
        let mut refused: Option<String> = None;
        while !awaited.is_empty() {
            let (answer, _) = self
                .socket
                .recv_from_full()
                .map_err(|e| format!("netlink receive: {e}"))?;
            let mut rest = &answer[..];
            while rest.len() >= 16 {
                let len = u32::from_ne_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
                let kind = u16::from_ne_bytes([rest[4], rest[5]]);
                let seq = u32::from_ne_bytes([rest[8], rest[9], rest[10], rest[11]]);
                if len < 16 || len > rest.len() {
                    break;
                }
                if kind == NLMSG_ERROR && len >= 20 {
                    let code = i32::from_ne_bytes([rest[16], rest[17], rest[18], rest[19]]);
                    let at = awaited.iter().position(|(s, _)| *s == seq);
                    let what = at.map(|at| awaited.remove(at).1);
                    if code != 0 && refused.is_none() {
                        let why = io::Error::from_raw_os_error(-code);
                        refused = Some(format!(
                            "{}: {why}",
                            what.unwrap_or_else(|| format!("message {seq}"))
                        ));
                        // A refused batch acknowledges nothing after it.
                        awaited.clear();
                    }
                }
                rest = &rest[len.next_multiple_of(4).min(rest.len())..];
            }
        }
        refused.map_or(Ok(()), Err)
    }
}
