//! Netlink messages, written by hand: the few the init sends are fixed in
//! shape. Every message that changes something is acknowledged.

use std::io;

use netlink_sys::{Socket, SocketAddr};

pub const REQUEST: u16 = 0x1;
pub const ACK: u16 = 0x4;
pub const EXCL: u16 = 0x200;
pub const CREATE: u16 = 0x400;
pub const APPEND: u16 = 0x800;
/// The type of an acknowledgement, whose error number is 0, and of a
/// refusal.
const ERROR: u16 = 2;
/// Set on an attribute that holds attributes.
const NESTED: u16 = 0x8000;
/// The length of a message's header.
const HEADER: usize = 16;

/// A message's body, or a run of attributes.
#[derive(Clone, Default)]
pub struct Bytes(Vec<u8>);

impl Bytes {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn raw(mut self, bytes: &[u8]) -> Self {
        self.0.extend_from_slice(bytes);
        self
    }

    /// Attributes made apart.
    pub fn then(self, attributes: &Self) -> Self {
        self.raw(&attributes.0)
    }

    /// An attribute: its length, type and value, padded to four bytes.
    pub fn attr(mut self, kind: u16, value: &[u8]) -> Self {
        // Every value here is a few hundred bytes at most.
        let len = u16::try_from(4 + value.len()).unwrap_or(u16::MAX);
        self.0.extend_from_slice(&len.to_ne_bytes());
        self.0.extend_from_slice(&kind.to_ne_bytes());
        self.0.extend_from_slice(value);
        self.0.resize(self.0.len().next_multiple_of(4), 0);
        self
    }

    /// An attribute that holds `inner`'s attributes.
    pub fn nest(self, kind: u16, inner: &Self) -> Self {
        self.attr(kind | NESTED, &inner.0)
    }

    /// A string attribute, with its terminating zero.
    pub fn string(self, kind: u16, value: &str) -> Self {
        self.attr(kind, &[value.as_bytes(), b"\0"].concat())
    }

    /// A 32-bit attribute in network byte order, as nftables takes them.
    pub fn be32(self, kind: u16, value: u32) -> Self {
        self.attr(kind, &value.to_be_bytes())
    }
}

/// Messages to send as one datagram, and what each acknowledged one does,
/// for the line that says which the kernel refused.
#[derive(Default)]
struct Queue {
    sequence: u32,
    bytes: Vec<u8>,
    awaited: Vec<(u32, String)>,
}

impl Queue {
    fn push(&mut self, kind: u16, flags: u16, body: &Bytes, what: &str) {
        self.sequence += 1;
        let len = u32::try_from(HEADER + body.0.len()).unwrap_or(u32::MAX);
        self.bytes.extend_from_slice(&len.to_ne_bytes());
        self.bytes.extend_from_slice(&kind.to_ne_bytes());
        self.bytes.extend_from_slice(&flags.to_ne_bytes());
        self.bytes.extend_from_slice(&self.sequence.to_ne_bytes());
        // The sender's port, which the kernel fills in.
        self.bytes.extend_from_slice(&[0; 4]);
        self.bytes.extend_from_slice(&body.0);
        self.bytes.resize(self.bytes.len().next_multiple_of(4), 0);
        if flags & ACK != 0 {
            self.awaited.push((self.sequence, what.to_owned()));
        }
    }

    /// Takes the acknowledgements in one answer of the kernel's off what is
    /// awaited. A refusal is the error, whichever message it names: a batch
    /// that cannot be committed is refused in the name of its first, which
    /// asked for no acknowledgement.
    fn answered(&mut self, mut answer: &[u8]) -> Result<(), String> {
        while let Some((header, _)) = answer.split_first_chunk::<HEADER>() {
            let word = |at: usize| {
                u32::from_ne_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
            };
            let (len, sequence) = (word(0) as usize, word(8));
            let kind = u16::from_ne_bytes([header[4], header[5]]);
            let body = answer
                .get(HEADER..len)
                .ok_or("netlink: an answer that is cut short")?;
            if kind == ERROR {
                let code = body
                    .first_chunk()
                    .map(|c| i32::from_ne_bytes(*c))
                    .ok_or("netlink: an answer that is cut short")?;
                let at = self.awaited.iter().position(|(s, _)| *s == sequence);
                let what = at.map(|at| self.awaited.remove(at).1);
                if code != 0 {
                    let what = what.unwrap_or_else(|| "the transaction".to_owned());
                    let why = io::Error::from_raw_os_error(code.wrapping_neg());
                    return Err(format!("{what}: {why}"));
                }
            }
            answer = answer.get(len.next_multiple_of(4)..).unwrap_or_default();
        }
        Ok(())
    }
}

/// A netlink socket of one protocol, and the messages queued on it.
pub struct Netlink {
    socket: Socket,
    queue: Queue,
}

impl Netlink {
    pub fn open(protocol: isize) -> io::Result<Self> {
        let mut socket = Socket::new(protocol)?;
        socket.bind_auto()?;
        socket.connect(&SocketAddr::new(0, 0))?;
        // The kernel handles what it is sent, and has queued every answer,
        // before the send returns. So nothing is waited for, and an answer
        // that is not there is an error, not a boot that hangs.
        socket.set_non_blocking(true)?;
        Ok(Self {
            socket,
            queue: Queue::default(),
        })
    }

    /// Queues a message of `kind` with `flags` and `body`; `what` names it
    /// if it is acknowledged ([`ACK`]).
    pub fn queue(&mut self, kind: u16, flags: u16, body: &Bytes, what: &str) {
        self.queue.push(kind, flags, body, what);
    }

    /// Sends what is queued as one datagram, and reads the kernel's answer
    /// to every acknowledged message.
    ///
    /// # Errors
    ///
    /// The first message the kernel refused, and why.
    pub fn send(&mut self) -> Result<(), String> {
        let bytes = std::mem::take(&mut self.queue.bytes);
        self.socket
            .send(&bytes, 0)
            .map_err(|e| format!("netlink send: {e}"))?;
        while let Some((_, what)) = self.queue.awaited.first() {
            let (answer, _) = self
                .socket
                .recv_from_full()
                .map_err(|e| format!("{what}: no answer of the kernel's: {e}"))?;
            self.queue.answered(&answer)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_its_header_and_padded_attributes() {
        let mut queue = Queue::default();
        let inner = Bytes::new().be32(2, 7);
        let body = Bytes::new().string(1, "relay").nest(4, &inner);
        queue.push(0x0a00, REQUEST | ACK, &body, "the table");
        let mut want = Vec::new();
        want.extend_from_slice(&40u32.to_ne_bytes());
        want.extend_from_slice(&0x0a00u16.to_ne_bytes());
        want.extend_from_slice(&5u16.to_ne_bytes());
        want.extend_from_slice(&1u32.to_ne_bytes());
        want.extend_from_slice(&[0; 4]);
        want.extend_from_slice(&10u16.to_ne_bytes());
        want.extend_from_slice(&1u16.to_ne_bytes());
        want.extend_from_slice(b"relay\0\0\0");
        want.extend_from_slice(&12u16.to_ne_bytes());
        want.extend_from_slice(&0x8004u16.to_ne_bytes());
        want.extend_from_slice(&8u16.to_ne_bytes());
        want.extend_from_slice(&2u16.to_ne_bytes());
        want.extend_from_slice(&[0, 0, 0, 7]);
        assert_eq!(queue.bytes, want);
    }

    /// An answer of the kernel's: the error message for `sequence`, and the
    /// header it echoes.
    fn answer(sequence: u32, code: i32) -> Vec<u8> {
        let mut m = Vec::new();
        m.extend_from_slice(&36u32.to_ne_bytes());
        m.extend_from_slice(&ERROR.to_ne_bytes());
        m.extend_from_slice(&[0; 2]);
        m.extend_from_slice(&sequence.to_ne_bytes());
        m.extend_from_slice(&[0; 4]);
        m.extend_from_slice(&code.to_ne_bytes());
        m.resize(36, 0);
        m
    }

    fn queued() -> Queue {
        let mut queue = Queue::default();
        queue.push(1, REQUEST, &Bytes::new(), "");
        queue.push(2, REQUEST | ACK, &Bytes::new(), "the first");
        queue.push(3, REQUEST | ACK, &Bytes::new(), "the second");
        queue
    }

    #[test]
    fn every_acknowledged_message_is_awaited() {
        let mut queue = queued();
        assert_eq!(queue.answered(&answer(2, 0)), Ok(()));
        assert_eq!(queue.awaited, [(3, "the second".to_owned())]);
        // Several answers may share a datagram.
        let mut queue = queued();
        assert_eq!(
            queue.answered(&[answer(2, 0), answer(3, 0)].concat()),
            Ok(())
        );
        assert_eq!(queue.awaited, []);
    }

    #[test]
    fn a_refusal_names_its_message() {
        assert_eq!(
            queued().answered(&[answer(2, 0), answer(3, -17)].concat()),
            Err("the second: File exists (os error 17)".to_owned())
        );
        // The commit's own refusal, in the name of the batch's first message.
        assert_eq!(
            queued().answered(&answer(1, -12)),
            Err("the transaction: Cannot allocate memory (os error 12)".to_owned())
        );
    }

    #[test]
    fn an_answer_cut_short_is_an_error() {
        let whole = answer(2, 0);
        for len in 16..whole.len() {
            assert!(queued().answered(&whole[..len]).is_err(), "{len}");
        }
    }
}
