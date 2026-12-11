//! A strict JSON reader (RFC 8259) for what the relay decodes itself: the
//! claim (`relay-claim` CLAIM-17, CLAIM-18; N7) and the environment's
//! payload (CLAIM-28).
//!
//! Strict means: the input is UTF-8; one value with nothing after it but
//! white space; no member name repeated in an object; no lone surrogate in a
//! string; and nesting no deeper than [`MAX_DEPTH`]. Numbers are kept as the
//! text they were written as, for the caller to read.

use std::fmt;

/// How deep arrays and objects may nest. The claim nests two deep; the
/// bound only stops a hostile body from exhausting the stack.
pub const MAX_DEPTH: usize = 64;

/// A JSON value. An object keeps its members in the order they were written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// `null`.
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// A number, as the text it was written as.
    Number(String),
    /// A string, its escapes decoded.
    String(String),
    /// An array.
    Array(Vec<Value>),
    /// An object, its members in order, no name repeated.
    Object(Vec<(String, Value)>),
}

impl Value {
    /// What kind of value this is, as a refusal names it.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "a boolean",
            Self::Number(_) => "a number",
            Self::String(_) => "a string",
            Self::Array(_) => "an array",
            Self::Object(_) => "an object",
        }
    }
}

/// Why a body is not one strict JSON value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The input is not UTF-8.
    NotUtf8,
    /// The input is not JSON at this byte offset.
    Syntax {
        /// Where, in bytes from the start.
        offset: usize,
        /// What was expected or found.
        what: &'static str,
    },
    /// Something follows the value, at this byte offset.
    Trailing(usize),
    /// An object names this member twice.
    Repeated(String),
    /// Arrays and objects nest deeper than [`MAX_DEPTH`].
    TooDeep,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotUtf8 => f.write_str("not JSON: not UTF-8"),
            Self::Syntax { offset, what } => write!(f, "not JSON at byte {offset}: {what}"),
            Self::Trailing(offset) => write!(f, "data after the JSON value, at byte {offset}"),
            Self::Repeated(name) => write!(f, "the member \"{name}\" appears twice"),
            Self::TooDeep => write!(f, "not JSON: nested deeper than {MAX_DEPTH}"),
        }
    }
}

/// Reads `input` as exactly one JSON value.
///
/// # Errors
///
/// [`Error`] says why `input` is not one strict JSON value.
pub fn parse(input: &[u8]) -> Result<Value, Error> {
    if std::str::from_utf8(input).is_err() {
        return Err(Error::NotUtf8);
    }
    let mut reader = Reader { input, at: 0 };
    reader.space();
    let value = reader.value(0)?;
    reader.space();
    if reader.at < input.len() {
        return Err(Error::Trailing(reader.at));
    }
    Ok(value)
}

struct Reader<'a> {
    input: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn peek(&self) -> Option<u8> {
        self.input.get(self.at).copied()
    }

    fn fail<T>(&self, what: &'static str) -> Result<T, Error> {
        Err(Error::Syntax {
            offset: self.at,
            what,
        })
    }

    fn space(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.peek() {
            self.at += 1;
        }
    }

    fn literal(&mut self, word: &'static [u8], value: Value) -> Result<Value, Error> {
        if self.input[self.at..].starts_with(word) {
            self.at += word.len();
            Ok(value)
        } else {
            self.fail("an unknown literal")
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value, Error> {
        match self.peek() {
            None => self.fail("a value, at the end of the input"),
            Some(b'{') => self.object(depth + 1),
            Some(b'[') => self.array(depth + 1),
            Some(b'"') => self.string().map(Value::String),
            Some(b't') => self.literal(b"true", Value::Bool(true)),
            Some(b'f') => self.literal(b"false", Value::Bool(false)),
            Some(b'n') => self.literal(b"null", Value::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => self.fail("a value"),
        }
    }

    fn object(&mut self, depth: usize) -> Result<Value, Error> {
        if depth > MAX_DEPTH {
            return Err(Error::TooDeep);
        }
        self.at += 1;
        let mut members: Vec<(String, Value)> = Vec::new();
        self.space();
        if self.peek() == Some(b'}') {
            self.at += 1;
            return Ok(Value::Object(members));
        }
        loop {
            self.space();
            if self.peek() != Some(b'"') {
                return self.fail("a member name");
            }
            let name = self.string()?;
            self.space();
            if self.peek() != Some(b':') {
                return self.fail("':' after a member name");
            }
            self.at += 1;
            self.space();
            let value = self.value(depth)?;
            if members.iter().any(|(n, _)| *n == name) {
                return Err(Error::Repeated(name));
            }
            members.push((name, value));
            self.space();
            match self.peek() {
                Some(b',') => self.at += 1,
                Some(b'}') => {
                    self.at += 1;
                    return Ok(Value::Object(members));
                }
                _ => return self.fail("',' or '}' in an object"),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<Value, Error> {
        if depth > MAX_DEPTH {
            return Err(Error::TooDeep);
        }
        self.at += 1;
        let mut items = Vec::new();
        self.space();
        if self.peek() == Some(b']') {
            self.at += 1;
            return Ok(Value::Array(items));
        }
        loop {
            self.space();
            items.push(self.value(depth)?);
            self.space();
            match self.peek() {
                Some(b',') => self.at += 1,
                Some(b']') => {
                    self.at += 1;
                    return Ok(Value::Array(items));
                }
                _ => return self.fail("',' or ']' in an array"),
            }
        }
    }

    fn digits(&mut self) -> usize {
        let start = self.at;
        while let Some(b'0'..=b'9') = self.peek() {
            self.at += 1;
        }
        self.at - start
    }

    fn number(&mut self) -> Result<Value, Error> {
        let start = self.at;
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        match self.peek() {
            Some(b'0') => self.at += 1,
            Some(b'1'..=b'9') => {
                self.digits();
            }
            _ => return self.fail("a digit"),
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            if self.digits() == 0 {
                return self.fail("a digit after '.'");
            }
        }
        if let Some(b'e' | b'E') = self.peek() {
            self.at += 1;
            if let Some(b'+' | b'-') = self.peek() {
                self.at += 1;
            }
            if self.digits() == 0 {
                return self.fail("a digit in an exponent");
            }
        }
        // The input is UTF-8 and these bytes are ASCII.
        let text = String::from_utf8_lossy(&self.input[start..self.at]).into_owned();
        Ok(Value::Number(text))
    }

    fn hex4(&mut self) -> Result<u32, Error> {
        let mut unit = 0u32;
        for _ in 0..4 {
            let Some(digit) = self.peek().and_then(|b| char::from(b).to_digit(16)) else {
                return self.fail("four hexadecimal digits after \\u");
            };
            unit = unit * 16 + digit;
            self.at += 1;
        }
        Ok(unit)
    }

    fn string(&mut self) -> Result<String, Error> {
        self.at += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let Some(byte) = self.peek() else {
                return self.fail("the end of a string");
            };
            match byte {
                b'"' => {
                    self.at += 1;
                    // Only whole UTF-8 sequences and encoded chars were
                    // pushed, so this cannot fail.
                    return String::from_utf8(out).or_else(|_| self.fail("UTF-8 in a string"));
                }
                b'\\' => {
                    self.at += 1;
                    let escaped = match self.peek() {
                        Some(b'"') => '"',
                        Some(b'\\') => '\\',
                        Some(b'/') => '/',
                        Some(b'b') => '\u{8}',
                        Some(b'f') => '\u{c}',
                        Some(b'n') => '\n',
                        Some(b'r') => '\r',
                        Some(b't') => '\t',
                        Some(b'u') => {
                            self.at += 1;
                            let c = self.unicode_escape()?;
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                            continue;
                        }
                        _ => return self.fail("an escape"),
                    };
                    self.at += 1;
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(escaped.encode_utf8(&mut buf).as_bytes());
                }
                0..=0x1f => return self.fail("a control character in a string"),
                _ => {
                    out.push(byte);
                    self.at += 1;
                }
            }
        }
    }

    /// The char of a `\u` escape whose `\u` has been read, joining a
    /// surrogate pair; a lone surrogate is refused.
    fn unicode_escape(&mut self) -> Result<char, Error> {
        let first = self.hex4()?;
        let code = match first {
            0xd800..=0xdbff => {
                if !self.input[self.at..].starts_with(b"\\u") {
                    return self.fail("a low surrogate after a high one");
                }
                self.at += 2;
                let second = self.hex4()?;
                if !(0xdc00..=0xdfff).contains(&second) {
                    return self.fail("a low surrogate after a high one");
                }
                0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00)
            }
            0xdc00..=0xdfff => return self.fail("a high surrogate before a low one"),
            _ => first,
        };
        match char::from_u32(code) {
            Some(c) => Ok(c),
            None => self.fail("a Unicode scalar value"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Error, Value, parse};

    #[test]
    fn reads_every_kind() {
        let v = parse(br#" {"a": [1, -0.5e+3, true, false, null], "b": "x\u00e9\ud83d\ude00\n"} "#)
            .unwrap();
        assert_eq!(
            v,
            Value::Object(vec![
                (
                    "a".into(),
                    Value::Array(vec![
                        Value::Number("1".into()),
                        Value::Number("-0.5e+3".into()),
                        Value::Bool(true),
                        Value::Bool(false),
                        Value::Null,
                    ])
                ),
                ("b".into(), Value::String("x\u{e9}\u{1f600}\n".into())),
            ])
        );
    }

    #[test]
    fn refuses_what_is_not_strict() {
        for (input, want) in [
            (&b""[..], "Syntax"),
            (b"{\"a\":1} x", "Trailing"),
            (b"{\"a\":1,\"a\":2}", "Repeated"),
            (b"{\"a\":1,}", "Syntax"),
            (b"[1,]", "Syntax"),
            (b"01", "Trailing"),
            (b"1.", "Syntax"),
            (b"\"\\ud800\"", "Syntax"),
            (b"\"\\udc00\"", "Syntax"),
            (b"\"a\tb\"", "Syntax"),
            (b"\"\\x\"", "Syntax"),
            (b"nul", "Syntax"),
            (b"\xff", "NotUtf8"),
        ] {
            let got = parse(input).unwrap_err();
            let kind = match got {
                Error::NotUtf8 => "NotUtf8",
                Error::Syntax { .. } => "Syntax",
                Error::Trailing(_) => "Trailing",
                Error::Repeated(_) => "Repeated",
                Error::TooDeep => "TooDeep",
            };
            assert_eq!(kind, want, "{:?}", String::from_utf8_lossy(input));
        }
    }

    #[test]
    fn bounds_nesting() {
        let deep = "[".repeat(super::MAX_DEPTH + 1) + &"]".repeat(super::MAX_DEPTH + 1);
        assert_eq!(parse(deep.as_bytes()), Err(Error::TooDeep));
        let ok = "[".repeat(super::MAX_DEPTH) + &"]".repeat(super::MAX_DEPTH);
        assert!(parse(ok.as_bytes()).is_ok());
    }

    #[test]
    fn repeated_names_are_per_object() {
        assert!(parse(br#"{"a":{"a":1},"b":{"a":2}}"#).is_ok());
    }
}
