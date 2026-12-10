//! A strict check of the environment's metadata (`relay-claim` CLAIM-28;
//! N8): one CBOR data item (RFC 8949), well formed, that is a map with no
//! tag, whose keys are text strings, none repeated, with nothing after it.
//! The values inside the map may be any well-formed item.
//!
//! It also encodes the few shapes the relay writes itself, the ledger's
//! header and record metadata, with [`Item`]: definite lengths, the
//! shortest heads, keys in the order given.

use std::fmt;

/// How deep items may nest, so that a hostile item cannot exhaust the stack.
pub const MAX_DEPTH: usize = 64;

/// Why bytes are not one CBOR map with distinct text keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not well-formed CBOR at this byte offset.
    Malformed(usize),
    /// Items nest deeper than [`MAX_DEPTH`].
    TooDeep,
    /// The item is not a map: it is this.
    NotMap(&'static str),
    /// A key of the map is not a text string.
    KeyNotText,
    /// A key appears twice.
    Repeated(String),
    /// Bytes follow the map, from this offset.
    Trailing(usize),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed(at) => write!(f, "not well-formed CBOR at byte {at}"),
            Self::TooDeep => write!(f, "CBOR nested deeper than {MAX_DEPTH}"),
            Self::NotMap(what) => write!(f, "not a CBOR map but {what}"),
            Self::KeyNotText => f.write_str("a key of the CBOR map is not a text string"),
            Self::Repeated(key) => write!(f, "the key \"{key}\" appears twice in the CBOR map"),
            Self::Trailing(at) => write!(f, "bytes after the CBOR map, from byte {at}"),
        }
    }
}

/// Checks that `bytes` is one CBOR map with distinct text keys and nothing
/// after it.
///
/// # Errors
///
/// [`Error`] says what does not hold.
pub fn check_map(bytes: &[u8]) -> Result<(), Error> {
    let mut reader = Reader { bytes, at: 0 };
    let Some(&first) = bytes.first() else {
        return Err(Error::Malformed(0));
    };
    let kind = match first >> 5 {
        5 => None,
        0 | 1 => Some("an integer"),
        2 => Some("a byte string"),
        3 => Some("a text string"),
        4 => Some("an array"),
        6 => Some("a tagged item"),
        _ => Some(match first {
            0xf6 => "null",
            0xf7 => "undefined",
            0xf4 | 0xf5 => "a boolean",
            _ => "a simple value or a float",
        }),
    };
    if let Some(kind) = kind {
        return Err(Error::NotMap(kind));
    }
    let (_, count) = reader.head()?;
    let mut keys: Vec<String> = Vec::new();
    let mut remaining = count;
    loop {
        match remaining {
            Some(0) => break,
            None if reader.peek() == Some(0xff) => {
                reader.at += 1;
                break;
            }
            _ => {}
        }
        let key = reader.key()?;
        if keys.contains(&key) {
            return Err(Error::Repeated(key));
        }
        keys.push(key);
        reader.item(1)?;
        remaining = remaining.map(|n| n - 1);
    }
    if reader.at < bytes.len() {
        return Err(Error::Trailing(reader.at));
    }
    Ok(())
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn take(&mut self, n: usize) -> Result<&[u8], Error> {
        let end = self.at.checked_add(n).ok_or(Error::Malformed(self.at))?;
        let slice = self
            .bytes
            .get(self.at..end)
            .ok_or(Error::Malformed(self.at))?;
        self.at = end;
        Ok(slice)
    }

    /// Reads an item's head: its major type and its argument, `None` for an
    /// indefinite length (major types 2 to 5 only).
    fn head(&mut self) -> Result<(u8, Option<u64>), Error> {
        let start = self.at;
        let first = self.take(1)?[0];
        let (major, info) = (first >> 5, first & 0x1f);
        let argument = match info {
            0..=23 => Some(u64::from(info)),
            24..=27 => {
                let width = 1usize << (info - 24);
                let mut value = 0u64;
                for &b in self.take(width)? {
                    value = (value << 8) | u64::from(b);
                }
                Some(value)
            }
            31 if (2..=5).contains(&major) || major == 7 => None,
            _ => return Err(Error::Malformed(start)),
        };
        Ok((major, argument))
    }

    fn length(&self, n: u64) -> Result<usize, Error> {
        usize::try_from(n).map_err(|_| Error::Malformed(self.at))
    }

    /// Reads a text-string key and returns it.
    fn key(&mut self) -> Result<String, Error> {
        let start = self.at;
        if self.peek().map(|b| b >> 5) != Some(3) {
            return Err(Error::KeyNotText);
        }
        let mut text = Vec::new();
        match self.head()?.1 {
            Some(n) => {
                let n = self.length(n)?;
                text.extend_from_slice(self.take(n)?);
            }
            None => loop {
                if self.peek() == Some(0xff) {
                    self.at += 1;
                    break;
                }
                let (major, n) = self.head()?;
                let (3, Some(n)) = (major, n) else {
                    return Err(Error::Malformed(start));
                };
                let n = self.length(n)?;
                text.extend_from_slice(self.take(n)?);
            },
        }
        String::from_utf8(text).map_err(|_| Error::Malformed(start))
    }

    /// Skips one well-formed item.
    fn item(&mut self, depth: usize) -> Result<(), Error> {
        if depth > MAX_DEPTH {
            return Err(Error::TooDeep);
        }
        let start = self.at;
        let (major, argument) = self.head()?;
        match (major, argument) {
            (0 | 1, _) => {}
            (2 | 3, Some(n)) => {
                let n = self.length(n)?;
                let chunk = self.take(n)?;
                if major == 3 && std::str::from_utf8(chunk).is_err() {
                    return Err(Error::Malformed(start));
                }
            }
            (2 | 3, None) => loop {
                if self.peek() == Some(0xff) {
                    self.at += 1;
                    break;
                }
                let (chunk_major, n) = self.head()?;
                let Some(n) = n.filter(|_| chunk_major == major) else {
                    return Err(Error::Malformed(start));
                };
                let n = self.length(n)?;
                self.take(n)?;
            },
            (4 | 5, Some(n)) => {
                let items = if major == 5 {
                    n.checked_mul(2)
                } else {
                    Some(n)
                };
                let items = items.ok_or(Error::Malformed(start))?;
                // Each item takes a byte at least: a count past the input is
                // malformed before anything is allocated or looped.
                if items > (self.bytes.len() - self.at) as u64 {
                    return Err(Error::Malformed(start));
                }
                for _ in 0..items {
                    self.item(depth + 1)?;
                }
            }
            (4 | 5, None) => {
                let mut count = 0u64;
                loop {
                    if self.peek() == Some(0xff) {
                        self.at += 1;
                        break;
                    }
                    self.item(depth + 1)?;
                    count += 1;
                }
                if major == 5 && !count.is_multiple_of(2) {
                    return Err(Error::Malformed(start));
                }
            }
            (6, _) => self.item(depth + 1)?,
            (7, Some(value)) => {
                // A one-byte simple value below 32 is malformed (RFC 8949,
                // 3.3); infos 28 to 30 were refused in head.
                if self.bytes[start] == 0xf8 && value < 32 {
                    return Err(Error::Malformed(start));
                }
            }
            // A break outside an indefinite-length item.
            _ => return Err(Error::Malformed(start)),
        }
        Ok(())
    }
}

/// A CBOR item the relay writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// An integer.
    Int(i64),
    /// A text string.
    Text(String),
    /// An array.
    Array(Vec<Item>),
    /// A map with text keys, in this order.
    Map(Vec<(String, Item)>),
}

impl Item {
    /// The item's encoding.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode_into(&mut out);
        out
    }

    fn encode_into(&self, out: &mut Vec<u8>) {
        match self {
            Self::Int(n) => match u64::try_from(*n) {
                Ok(n) => head(out, 0, n),
                // -1 - n, which fits a u64 for every negative i64.
                Err(_) => head(out, 1, (-1 - *n).unsigned_abs()),
            },
            Self::Text(text) => {
                head(out, 3, text.len() as u64);
                out.extend_from_slice(text.as_bytes());
            }
            Self::Array(items) => {
                head(out, 4, items.len() as u64);
                for item in items {
                    item.encode_into(out);
                }
            }
            Self::Map(entries) => {
                head(out, 5, entries.len() as u64);
                for (key, value) in entries {
                    Self::Text(key.clone()).encode_into(out);
                    value.encode_into(out);
                }
            }
        }
    }
}

/// An item's head in its shortest form.
fn head(out: &mut Vec<u8>, major: u8, n: u64) {
    let major = major << 5;
    match n {
        0..=23 => out.push(major | n.to_be_bytes()[7]),
        24..=0xff => out.extend_from_slice(&[major | 0x18, n.to_be_bytes()[7]]),
        0x100..=0xffff => {
            out.push(major | 0x19);
            out.extend_from_slice(&n.to_be_bytes()[6..]);
        }
        0x1_0000..=0xffff_ffff => {
            out.push(major | 0x1a);
            out.extend_from_slice(&n.to_be_bytes()[4..]);
        }
        _ => {
            out.push(major | 0x1b);
            out.extend_from_slice(&n.to_be_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Error, Item, check_map};

    #[test]
    fn encodes_the_rfc_examples() {
        for (item, want) in [
            (Item::Int(0), &[0x00][..]),
            (Item::Int(23), &[0x17]),
            (Item::Int(24), &[0x18, 0x18]),
            (Item::Int(1000), &[0x19, 0x03, 0xe8]),
            (Item::Int(1_000_000), &[0x1a, 0x00, 0x0f, 0x42, 0x40]),
            (
                Item::Int(i64::MAX),
                &[0x1b, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
            ),
            (Item::Int(-1), &[0x20]),
            (Item::Int(-1000), &[0x39, 0x03, 0xe7]),
            (
                Item::Int(i64::MIN),
                &[0x3b, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
            ),
            (Item::Text("IETF".into()), &[0x64, 0x49, 0x45, 0x54, 0x46]),
            (
                Item::Array(vec![Item::Int(1), Item::Int(2)]),
                &[0x82, 0x01, 0x02],
            ),
            (
                Item::Map(vec![("a".into(), Item::Int(1))]),
                &[0xa1, 0x61, 0x61, 0x01],
            ),
        ] {
            assert_eq!(item.encode(), want, "{item:?}");
        }
        let map = Item::Map(vec![("k".into(), Item::Text("v".into()))]).encode();
        assert_eq!(check_map(&map), Ok(()));
    }

    #[test]
    fn accepts_maps_with_distinct_text_keys() {
        for bytes in [
            &[0xa0][..],
            &[0xa1, 0x61, b'a', 0x01],
            &[0xa2, 0x61, b'a', 0xf6, 0x61, b'b', 0x82, 0x01, 0xc1, 0x02],
            &[0xbf, 0x61, b'a', 0x9f, 0x01, 0xff, 0xff],
            &[
                0xa1, 0x7f, 0x61, b'a', 0x61, b'b', 0xff, 0x5f, 0x41, 0x00, 0xff,
            ],
            &[0xa1, 0x61, b'k', 0xfb, 0, 0, 0, 0, 0, 0, 0, 0],
        ] {
            assert_eq!(check_map(bytes), Ok(()), "{bytes:02x?}");
        }
    }

    #[test]
    fn refuses_what_the_spec_does_not_allow() {
        assert_eq!(check_map(&[]), Err(Error::Malformed(0)));
        assert_eq!(check_map(&[0x80]), Err(Error::NotMap("an array")));
        assert_eq!(check_map(&[0xf6]), Err(Error::NotMap("null")));
        assert_eq!(check_map(&[0xf7]), Err(Error::NotMap("undefined")));
        assert_eq!(
            check_map(&[0xc1, 0xa0]),
            Err(Error::NotMap("a tagged item"))
        );
        assert_eq!(check_map(&[0xa1, 0x01, 0x01]), Err(Error::KeyNotText));
        assert_eq!(check_map(&[0xa0, 0x00]), Err(Error::Trailing(1)));
        assert_eq!(
            check_map(&[0xa2, 0x61, b'a', 0x01, 0x61, b'a', 0x02]),
            Err(Error::Repeated("a".into()))
        );
        // Truncated, a reserved info, a stray break, a bad one-byte simple
        // value, a huge count, invalid UTF-8 in a value.
        for bytes in [
            &[0xa1, 0x61, b'a'][..],
            &[0xa1, 0x61, b'a', 0x1c],
            &[0xa1, 0x61, b'a', 0xff],
            &[0xa1, 0x61, b'a', 0xf8, 0x10],
            &[
                0xa1, 0x61, b'a', 0x9b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            ],
            &[0xa1, 0x61, b'a', 0x61, 0xff],
        ] {
            assert!(
                matches!(check_map(bytes), Err(Error::Malformed(_))),
                "{bytes:02x?}"
            );
        }
    }

    #[test]
    fn bounds_nesting() {
        let mut deep = vec![0xa1, 0x61, b'a'];
        deep.extend(std::iter::repeat_n(0x81, super::MAX_DEPTH + 1));
        deep.push(0x00);
        assert_eq!(check_map(&deep), Err(Error::TooDeep));
    }
}
