//! Standard base64 with padding (RFC 4648, section 4), decoded strictly:
//! the length a multiple of four, no white space, padding only at the end,
//! and the unused bits of the last group zero.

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

#[cfg(test)]
mod tests {
    use super::{Error, decode};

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
    fn refuses_what_is_not_strict() {
        for text in [
            "Zg", "Zg=", "Zh==", "Zm9=", "Zg==Zg==", "Z===", "Zm 9v", "Zm9v\n", "e30*", "-_8=",
        ] {
            assert_eq!(decode(text.as_bytes()), Err(Error), "{text}");
        }
    }
}
