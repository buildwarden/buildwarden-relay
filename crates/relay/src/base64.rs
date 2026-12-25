//! Standard base64 with padding (RFC 4648, section 4), decoded strictly:
//! the length a multiple of four, no white space, padding only at the end,
//! and the unused bits of the last group zero.

/// The alphabet, in value order.
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Why a string is not standard base64 with padding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error;

fn sextet(byte: u8) -> Option<u32> {
    let v = match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    };
    Some(u32::from(v))
}

/// Decodes `text`.
///
/// # Errors
///
/// [`Error`] when `text` is not standard base64 with padding.
pub fn decode(text: &[u8]) -> Result<Vec<u8>, Error> {
    if !text.len().is_multiple_of(4) {
        return Err(Error);
    }
    let groups = text.len() / 4;
    let mut out = Vec::with_capacity(groups * 3);
    for (index, group) in text.as_chunks::<4>().0.iter().enumerate() {
        let last = index + 1 == groups;
        let pad = match (group[2], group[3]) {
            (b'=', b'=') if last => 2,
            (_, b'=') if last => 1,
            _ => 0,
        };
        let mut word = 0u32;
        for &byte in &group[..4 - pad] {
            word = (word << 6) | sextet(byte).ok_or(Error)?;
        }
        word <<= 6 * pad;
        let bytes = word.to_be_bytes();
        let keep = 3 - pad;
        // The bits past the last whole byte must be zero.
        if pad > 0 && bytes[1 + keep..].iter().any(|&b| b != 0) {
            return Err(Error);
        }
        out.extend_from_slice(&bytes[1..=keep]);
    }
    Ok(out)
}

/// Encodes `bytes`, with padding.
#[must_use]
pub fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let mut word = [0u8; 4];
        word[1..=group.len()].copy_from_slice(group);
        let word = u32::from_be_bytes(word);
        for i in 0..4 {
            if i <= group.len() {
                let sextet = (word >> (18 - 6 * i)) & 0x3f;
                out.push(char::from(ALPHABET[sextet as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Error, decode, encode};

    #[test]
    fn decodes_the_rfc_vectors() {
        for (text, want) in [
            ("", ""),
            ("Zg==", "f"),
            ("Zm8=", "fo"),
            ("Zm9v", "foo"),
            ("Zm9vYg==", "foob"),
            ("Zm9vYmE=", "fooba"),
            ("Zm9vYmFy", "foobar"),
        ] {
            assert_eq!(decode(text.as_bytes()).unwrap(), want.as_bytes());
        }
        assert_eq!(decode(b"+/+/").unwrap(), [0xfb, 0xff, 0xbf]);
    }

    #[test]
    fn encodes_the_rfc_vectors() {
        for (want, bytes) in [
            ("", ""),
            ("Zg==", "f"),
            ("Zm8=", "fo"),
            ("Zm9v", "foo"),
            ("Zm9vYg==", "foob"),
            ("Zm9vYmE=", "fooba"),
            ("Zm9vYmFy", "foobar"),
        ] {
            assert_eq!(encode(bytes.as_bytes()), want);
        }
        assert_eq!(encode(&[0xfb, 0xff, 0xbf]), "+/+/");
    }

    #[test]
    fn refuses_what_is_not_strict() {
        for text in [
            "Zg", "Zg=", "Zh==", "Zm9=", "Zg==Zg==", "Z===", "Zm 9v", "Zm9v\n", "e30*", "-_8=",
        ] {
            assert_eq!(decode(text.as_bytes()), Err(Error), "{text}");
        }
    }
}
