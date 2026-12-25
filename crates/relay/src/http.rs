//! HTTP/1.1 message heads and framing (RFC 9112), read on httparse, for
//! every request the relay serves or proxies and every response it reads
//! upstream (design, Decision 10).
//!
//! A head is kept as a [`HeaderBlock`]: the exact bytes received, from the
//! start line to the empty line that ends the head. That one byte string is
//! what the relay hashes into the ledger and what it captures, so the two
//! cannot differ (RELAY-02, N20). Heads are bounded at [`MAX_HEAD`].
//!
//! Framing is read strictly: a message with both `Transfer-Encoding` and
//! `Content-Length`, with differing lengths, or (a request) with a transfer
//! coding that does not end in `chunked` is refused, so that the relay and
//! the upstream cannot read one message's end differently. [`Chunked`]
//! removes the transfer coding from a body as it streams, so a body is
//! hashed with its content coding kept, and gives the trailer block (O6).

use std::fmt;

/// The largest head the relay reads, in bytes: a larger one from the build
/// gets `431`, and from an upstream a recorded `502`.
pub const MAX_HEAD: usize = 1 << 20;

/// The exact bytes of a head or a trailer section, its final empty line
/// included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderBlock(Vec<u8>);

impl HeaderBlock {
    /// Wraps bytes the relay composed itself, such as its own replies.
    #[must_use]
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// The bytes, as sent or received.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// Why a head or a body's framing cannot be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The head is not complete within [`MAX_HEAD`] bytes.
    TooLarge,
    /// The message is malformed, or framed ambiguously.
    Malformed(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "the head is over {MAX_HEAD} bytes"),
            Self::Malformed(what) => f.write_str(what),
        }
    }
}

/// A header field: its name as written and its value's bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    /// The name, as written.
    pub name: String,
    /// The value, without surrounding white space.
    pub value: Vec<u8>,
}

/// A request's head.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// The method.
    pub method: String,
    /// The request target, as written.
    pub target: String,
    /// The minor version: 0 for HTTP/1.0, 1 for HTTP/1.1.
    pub minor: u8,
    /// The header fields, in order.
    pub fields: Vec<Field>,
    /// The head's bytes.
    pub block: HeaderBlock,
}

/// A response's head.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    /// The status code.
    pub status: u16,
    /// The minor version.
    pub minor: u8,
    /// The header fields, in order.
    pub fields: Vec<Field>,
    /// The head's bytes.
    pub block: HeaderBlock,
}

fn header_room(buf: &[u8]) -> usize {
    buf.split(|&b| b == b'\n').count()
}

fn fields_of(headers: &[httparse::Header<'_>]) -> Vec<Field> {
    headers
        .iter()
        .map(|h| Field {
            name: h.name.to_owned(),
            value: h.value.to_vec(),
        })
        .collect()
}

fn complete(
    status: Result<httparse::Status<usize>, httparse::Error>,
    buf: &[u8],
) -> Result<Option<usize>, Error> {
    match status {
        Ok(httparse::Status::Complete(len)) if len <= MAX_HEAD => Ok(Some(len)),
        Ok(httparse::Status::Complete(_)) => Err(Error::TooLarge),
        Ok(httparse::Status::Partial) if buf.len() >= MAX_HEAD => Err(Error::TooLarge),
        Ok(httparse::Status::Partial) => Ok(None),
        Err(e) => Err(Error::Malformed(match e {
            httparse::Error::HeaderName => "a header field's name is malformed",
            httparse::Error::HeaderValue => "a header field's value is malformed",
            httparse::Error::NewLine => "a line does not end in CRLF",
            httparse::Error::Status => "the status is malformed",
            httparse::Error::Token => "the method or a token is malformed",
            httparse::Error::Version => "the version is not HTTP/1.0 or HTTP/1.1",
            httparse::Error::TooManyHeaders => "too many header fields",
        })),
    }
}

/// Reads a request's head from the start of `buf`: `Ok(None)` while it is
/// not complete, else the head and how many bytes of `buf` it took.
///
/// # Errors
///
/// [`Error`]: the head is over [`MAX_HEAD`], or malformed.
pub fn read_request(buf: &[u8]) -> Result<Option<(Request, usize)>, Error> {
    let buf = &buf[..buf.len().min(MAX_HEAD + 1)];
    let mut headers = vec![httparse::EMPTY_HEADER; header_room(buf)];
    let mut req = httparse::Request::new(&mut headers);
    let Some(len) = complete(req.parse(buf), buf)? else {
        return Ok(None);
    };
    let (Some(method), Some(target), Some(minor)) = (req.method, req.path, req.version) else {
        return Err(Error::Malformed("the request line is incomplete"));
    };
    let request = Request {
        method: method.to_owned(),
        target: target.to_owned(),
        minor,
        fields: fields_of(req.headers),
        block: HeaderBlock(buf[..len].to_vec()),
    };
    Ok(Some((request, len)))
}

/// Reads a response's head from the start of `buf`, as [`read_request`].
///
/// # Errors
///
/// [`Error`]: the head is over [`MAX_HEAD`], or malformed.
pub fn read_response(buf: &[u8]) -> Result<Option<(Response, usize)>, Error> {
    let buf = &buf[..buf.len().min(MAX_HEAD + 1)];
    let mut headers = vec![httparse::EMPTY_HEADER; header_room(buf)];
    let mut res = httparse::Response::new(&mut headers);
    let Some(len) = complete(res.parse(buf), buf)? else {
        return Ok(None);
    };
    let (Some(status), Some(minor)) = (res.code, res.version) else {
        return Err(Error::Malformed("the status line is incomplete"));
    };
    let response = Response {
        status,
        minor,
        fields: fields_of(res.headers),
        block: HeaderBlock(buf[..len].to_vec()),
    };
    Ok(Some((response, len)))
}

/// The values of the fields named `name`, compared without regard to ASCII
/// case.
pub fn values<'a>(fields: &'a [Field], name: &'a str) -> impl Iterator<Item = &'a [u8]> + 'a {
    fields
        .iter()
        .filter(move |f| f.name.eq_ignore_ascii_case(name))
        .map(|f| f.value.as_slice())
}

/// The elements of every field named `name`, each a comma-separated list,
/// trimmed of white space, empty elements left out.
#[must_use]
pub fn list(fields: &[Field], name: &str) -> Vec<Vec<u8>> {
    values(fields, name)
        .flat_map(|v| v.split(|&b| b == b','))
        .map(<[u8]>::trim_ascii)
        .filter(|e| !e.is_empty())
        .map(<[u8]>::to_vec)
        .collect()
}

/// Whether `Connection` lists `token`, as a case-insensitive token list
/// (N22).
#[must_use]
pub fn connection_has(fields: &[Field], token: &str) -> bool {
    list(fields, "connection")
        .iter()
        .any(|t| t.eq_ignore_ascii_case(token.as_bytes()))
}

/// Whether the connection stays open after this exchange (GUEST-47): an
/// HTTP/1.1 request unless the request or the response lists `close`; an
/// HTTP/1.0 request only when it lists `keep-alive` and the response does
/// not list `close`.
#[must_use]
pub fn keep_alive(request: &Request, response_fields: &[Field]) -> bool {
    if connection_has(&request.fields, "close") || connection_has(response_fields, "close") {
        return false;
    }
    request.minor >= 1 || connection_has(&request.fields, "keep-alive")
}

/// How a message's body ends (RFC 9112, section 6.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Framing {
    /// It has no body.
    Empty,
    /// It has this many bytes.
    Length(u64),
    /// It is chunked.
    Chunked,
    /// It ends when the connection closes (responses only).
    UntilClose,
}

/// The `Content-Length`, when given: equal values in every field and list
/// element, each only digits.
fn content_length(fields: &[Field]) -> Result<Option<u64>, Error> {
    let mut length = None;
    for element in list(fields, "content-length") {
        let value = std::str::from_utf8(&element)
            .ok()
            .filter(|v| v.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|v| v.parse::<u64>().ok())
            .ok_or(Error::Malformed("Content-Length is not a length"))?;
        if length.is_some_and(|l| l != value) {
            return Err(Error::Malformed(
                "Content-Length is given twice, differently",
            ));
        }
        length = Some(value);
    }
    if length.is_none() && values(fields, "content-length").next().is_some() {
        return Err(Error::Malformed("Content-Length is empty"));
    }
    Ok(length)
}

/// Whether `Transfer-Encoding` is given, and whether its last coding is
/// `chunked`.
fn transfer_coding(fields: &[Field]) -> Option<bool> {
    let codings = list(fields, "transfer-encoding");
    values(fields, "transfer-encoding").next()?;
    Some(
        codings
            .last()
            .is_some_and(|c| c.eq_ignore_ascii_case(b"chunked")),
    )
}

/// How a request's body ends.
///
/// # Errors
///
/// [`Error::Malformed`]: both `Transfer-Encoding` and `Content-Length`; a
/// transfer coding on HTTP/1.0 or not ending in `chunked`; a bad length.
pub fn request_framing(request: &Request) -> Result<Framing, Error> {
    let length = content_length(&request.fields)?;
    match transfer_coding(&request.fields) {
        Some(_) if length.is_some() => Err(Error::Malformed(
            "both Transfer-Encoding and Content-Length",
        )),
        Some(_) if request.minor == 0 => Err(Error::Malformed("Transfer-Encoding on HTTP/1.0")),
        Some(true) => Ok(Framing::Chunked),
        Some(false) => Err(Error::Malformed(
            "a transfer coding that does not end in chunked",
        )),
        None => Ok(match length {
            None | Some(0) => Framing::Empty,
            Some(n) => Framing::Length(n),
        }),
    }
}

/// How a response's body ends, for a request made with `method`.
///
/// # Errors
///
/// [`Error::Malformed`]: both `Transfer-Encoding` and `Content-Length`, or a
/// bad length.
pub fn response_framing(method: &str, response: &Response) -> Result<Framing, Error> {
    if method == "HEAD" || matches!(response.status, 100..=199 | 204 | 304) {
        return Ok(Framing::Empty);
    }
    let length = content_length(&response.fields)?;
    match transfer_coding(&response.fields) {
        Some(_) if length.is_some() => Err(Error::Malformed(
            "both Transfer-Encoding and Content-Length",
        )),
        Some(true) => Ok(Framing::Chunked),
        Some(false) => Ok(Framing::UntilClose),
        None => Ok(match length {
            None => Framing::UntilClose,
            Some(0) => Framing::Empty,
            Some(n) => Framing::Length(n),
        }),
    }
}

/// The largest chunk-size line the decoder reads, extensions included.
const MAX_CHUNK_LINE: usize = 4096;

/// Where a [`Chunked`] decoder is in the body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Reading a chunk-size line.
    Size,
    /// Reading this many more bytes of chunk data.
    Data(u64),
    /// Reading the CRLF after a chunk's data.
    DataEnd,
    /// The body has ended.
    Done,
}

/// What one call of [`Chunked::decode`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    /// How many bytes of the input it took. The caller forwards exactly
    /// these bytes, unchanged, and keeps the rest for the next call.
    pub consumed: usize,
    /// Set when the body has ended.
    pub end: Option<End>,
}

/// The end of a chunked body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct End {
    /// The trailer section's block, or `None` when it has no field.
    pub trailers: Option<HeaderBlock>,
}

/// A chunked body's decoder (RFC 9112, section 7.1): it takes the bytes as
/// they arrive and appends the data, its transfer coding removed, to the
/// caller's buffer.
#[derive(Clone, Debug)]
pub struct Chunked {
    state: State,
}

impl Default for Chunked {
    fn default() -> Self {
        Self::new()
    }
}

fn line_end(input: &[u8]) -> Option<usize> {
    input.windows(2).position(|w| w == b"\r\n")
}

impl Chunked {
    /// A decoder at the start of a body.
    #[must_use]
    pub fn new() -> Self {
        Self { state: State::Size }
    }

    /// Decodes as much of `input` as it can, appending data to `data`.
    /// Bytes it cannot use yet (a line not yet whole) are left unconsumed,
    /// and so is the last chunk until all that ends the body has come: some
    /// clients take the last chunk alone for the end, so whoever forwards the
    /// consumed bytes must be able to hold it back with the rest.
    ///
    /// # Errors
    ///
    /// [`Error::Malformed`] when the body is not chunked as RFC 9112 says,
    /// and [`Error::TooLarge`] when the trailer section is over
    /// [`MAX_HEAD`].
    pub fn decode(&mut self, input: &[u8], data: &mut Vec<u8>) -> Result<Progress, Error> {
        let mut at = 0;
        loop {
            let rest = &input[at..];
            match self.state {
                State::Done => {
                    return Ok(Progress {
                        consumed: at,
                        end: None,
                    });
                }
                State::Size => {
                    let Some(end) = line_end(rest) else {
                        if rest.len() > MAX_CHUNK_LINE {
                            return Err(Error::Malformed("a chunk-size line is too long"));
                        }
                        return Ok(Progress {
                            consumed: at,
                            end: None,
                        });
                    };
                    let size = chunk_size(&rest[..end])?;
                    let line = end + 2;
                    if size > 0 {
                        at += line;
                        self.state = State::Data(size);
                        continue;
                    }
                    let Some((len, trailers)) = trailer_section(&rest[line..])? else {
                        return Ok(Progress {
                            consumed: at,
                            end: None,
                        });
                    };
                    self.state = State::Done;
                    return Ok(Progress {
                        consumed: at + line + len,
                        end: Some(End { trailers }),
                    });
                }
                State::Data(left) => {
                    if rest.is_empty() {
                        return Ok(Progress {
                            consumed: at,
                            end: None,
                        });
                    }
                    let take = usize::try_from(left).map_or(rest.len(), |l| l.min(rest.len()));
                    data.extend_from_slice(&rest[..take]);
                    at += take;
                    let left = left - take as u64;
                    self.state = if left == 0 {
                        State::DataEnd
                    } else {
                        State::Data(left)
                    };
                }
                State::DataEnd => {
                    if rest.len() < 2 {
                        return Ok(Progress {
                            consumed: at,
                            end: None,
                        });
                    }
                    if &rest[..2] != b"\r\n" {
                        return Err(Error::Malformed("chunk data does not end in CRLF"));
                    }
                    at += 2;
                    self.state = State::Size;
                }
            }
        }
    }
}

/// The size of a chunk-size line (without its CRLF): hexadecimal digits,
/// then nothing, or extensions after `;` or white space.
fn chunk_size(line: &[u8]) -> Result<u64, Error> {
    let digits = line
        .iter()
        .position(|b| !b.is_ascii_hexdigit())
        .unwrap_or(line.len());
    let ext = &line[digits..];
    let ext_ok = ext.is_empty() || matches!(ext[0], b';' | b' ' | b'\t');
    if digits == 0 || digits > 16 || !ext_ok {
        return Err(Error::Malformed("a chunk size is malformed"));
    }
    if ext.iter().any(|&b| b == b'\n' || b == b'\r' || b == 0) {
        return Err(Error::Malformed("a chunk extension is malformed"));
    }
    line[..digits]
        .iter()
        .try_fold(0u64, |acc, &b| {
            let d = u64::from(char::from(b).to_digit(16)?);
            acc.checked_mul(16)?.checked_add(d)
        })
        .ok_or(Error::Malformed("a chunk size is too large"))
}

/// The fields of a trailer block that [`Chunked`] gave, in order.
#[must_use]
pub fn trailer_fields(block: &HeaderBlock) -> Vec<Field> {
    let mut headers = vec![httparse::EMPTY_HEADER; header_room(&block.0)];
    match httparse::parse_headers(&block.0, &mut headers) {
        Ok(httparse::Status::Complete((_, parsed))) => fields_of(parsed),
        _ => Vec::new(),
    }
}

/// The trailer section at the start of `rest`, what follows the last
/// chunk: its length and its block, if it has a field. `Ok(None)` while it is
/// not whole.
fn trailer_section(rest: &[u8]) -> Result<Option<(usize, Option<HeaderBlock>)>, Error> {
    if rest.starts_with(b"\r\n") {
        return Ok(Some((2, None)));
    }
    let Some(end) = rest.windows(4).position(|w| w == b"\r\n\r\n") else {
        if rest.len() > MAX_HEAD {
            return Err(Error::TooLarge);
        }
        return Ok(None);
    };
    let block = &rest[..end + 4];
    if block.len() > MAX_HEAD {
        return Err(Error::TooLarge);
    }
    let mut headers = vec![httparse::EMPTY_HEADER; header_room(block)];
    match httparse::parse_headers(block, &mut headers) {
        Ok(httparse::Status::Complete((len, _))) if len == block.len() => {
            Ok(Some((len, Some(HeaderBlock(block.to_vec())))))
        }
        _ => Err(Error::Malformed("the trailer section is malformed")),
    }
}

#[cfg(test)]
mod tests;
