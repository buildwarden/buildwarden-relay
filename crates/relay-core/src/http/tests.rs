use super::{
    Chunked, Error, Framing, HeaderBlock, MAX_HEAD, Progress, connection_has, keep_alive,
    read_request, read_response, request_framing, response_framing,
};

fn request(head: &str) -> super::Request {
    read_request(head.as_bytes()).unwrap().unwrap().0
}

fn response(head: &str) -> super::Response {
    read_response(head.as_bytes()).unwrap().unwrap().0
}

#[test]
fn keeps_the_head_bytes_exactly() {
    let head = "GET http://example.com/a?b HTTP/1.1\r\nHost: example.com\r\nX-Odd:  v  \r\nx-odd: w\r\n\r\n";
    let mut buf = head.as_bytes().to_vec();
    buf.extend_from_slice(b"body");
    let (req, len) = read_request(&buf).unwrap().unwrap();
    assert_eq!(len, head.len());
    assert_eq!(req.block, HeaderBlock::from_bytes(head.as_bytes().to_vec()));
    assert_eq!(
        (req.method.as_str(), req.target.as_str(), req.minor),
        ("GET", "http://example.com/a?b", 1)
    );
    let names: Vec<&str> = req.fields.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["Host", "X-Odd", "x-odd"]);
    assert_eq!(req.fields[1].value, b"v");
}

#[test]
fn waits_for_a_whole_head_and_bounds_it() {
    assert_eq!(read_request(b"GET / HTTP/1.1\r\nHost: a\r\n"), Ok(None));
    assert_eq!(read_response(b"HTTP/1.1 200 OK\r\n"), Ok(None));
    let mut big = b"GET / HTTP/1.1\r\nX: ".to_vec();
    big.resize(MAX_HEAD, b'a');
    assert_eq!(read_request(&big), Err(Error::TooLarge));
    big.extend_from_slice(b"\r\n\r\n");
    assert_eq!(read_request(&big), Err(Error::TooLarge));
    let mut many = b"GET / HTTP/1.1\r\n".to_vec();
    for _ in 0..10_000 {
        many.extend_from_slice(b"a: b\r\n");
    }
    many.extend_from_slice(b"\r\n");
    assert_eq!(read_request(&many).unwrap().unwrap().0.fields.len(), 10_000);
}

#[test]
fn refuses_malformed_heads() {
    for head in [
        &b"GET / HTTP/2.0\r\n\r\n"[..],
        b"GET / HTTP/1.1\r\nBad Name: x\r\n\r\n",
        b"GET / HTTP/1.1\r\nName : x\r\n\r\n",
        b"GET / HTTP/1.1\r\nA: b\r\n folded\r\n\r\n",
        b"G\x01T / HTTP/1.1\r\n\r\n",
    ] {
        assert!(
            matches!(read_request(head), Err(Error::Malformed(_))),
            "{:?}",
            String::from_utf8_lossy(head)
        );
    }
    assert!(matches!(
        read_response(b"HTTP/1.1 2000 OK\r\n\r\n"),
        Err(Error::Malformed(_))
    ));
}

#[test]
fn reads_connection_as_a_token_list() {
    let req = request("GET / HTTP/1.1\r\nConnection: Upgrade, KEEP-ALIVE\r\nconnection: x\r\n\r\n");
    assert!(connection_has(&req.fields, "keep-alive"));
    assert!(connection_has(&req.fields, "upgrade"));
    assert!(connection_has(&req.fields, "x"));
    assert!(!connection_has(&req.fields, "close"));
}

#[test]
fn keeps_connections_alive_per_guest_47() {
    let plain = response("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
    let closing = response("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
    assert!(keep_alive(
        &request("GET / HTTP/1.1\r\n\r\n"),
        &plain.fields
    ));
    assert!(!keep_alive(
        &request("GET / HTTP/1.1\r\n\r\n"),
        &closing.fields
    ));
    assert!(!keep_alive(
        &request("GET / HTTP/1.1\r\nConnection: Close\r\n\r\n"),
        &plain.fields
    ));
    assert!(!keep_alive(
        &request("GET / HTTP/1.0\r\n\r\n"),
        &plain.fields
    ));
    assert!(keep_alive(
        &request("GET / HTTP/1.0\r\nConnection: Keep-Alive\r\n\r\n"),
        &plain.fields
    ));
    assert!(!keep_alive(
        &request("GET / HTTP/1.0\r\nConnection: keep-alive\r\n\r\n"),
        &closing.fields
    ));
}

#[test]
fn frames_requests_strictly() {
    for (head, want) in [
        ("GET / HTTP/1.1\r\n\r\n", Framing::Empty),
        (
            "POST / HTTP/1.1\r\nContent-Length: 0\r\n\r\n",
            Framing::Empty,
        ),
        (
            "POST / HTTP/1.1\r\nContent-Length: 5\r\n\r\n",
            Framing::Length(5),
        ),
        (
            "POST / HTTP/1.1\r\nContent-Length: 5, 5\r\nContent-Length: 5\r\n\r\n",
            Framing::Length(5),
        ),
        (
            "POST / HTTP/1.1\r\nTransfer-Encoding: gzip, Chunked\r\n\r\n",
            Framing::Chunked,
        ),
    ] {
        assert_eq!(request_framing(&request(head)), Ok(want), "{head:?}");
    }
    for head in [
        "POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\n",
        "POST / HTTP/1.1\r\nTransfer-Encoding: chunked, gzip\r\n\r\n",
        "POST / HTTP/1.0\r\nTransfer-Encoding: chunked\r\n\r\n",
        "POST / HTTP/1.1\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\n",
        "POST / HTTP/1.1\r\nContent-Length: +5\r\n\r\n",
        "POST / HTTP/1.1\r\nContent-Length: 0x5\r\n\r\n",
        "POST / HTTP/1.1\r\nContent-Length:\r\n\r\n",
        "POST / HTTP/1.1\r\nContent-Length: 99999999999999999999\r\n\r\n",
    ] {
        assert!(
            matches!(request_framing(&request(head)), Err(Error::Malformed(_))),
            "{head:?}"
        );
    }
}

#[test]
fn frames_responses() {
    for (method, head, want) in [
        (
            "HEAD",
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n",
            Framing::Empty,
        ),
        ("GET", "HTTP/1.1 204 No Content\r\n\r\n", Framing::Empty),
        (
            "GET",
            "HTTP/1.1 304 Not Modified\r\nContent-Length: 5\r\n\r\n",
            Framing::Empty,
        ),
        ("GET", "HTTP/1.1 103 Early Hints\r\n\r\n", Framing::Empty),
        (
            "GET",
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n",
            Framing::Length(5),
        ),
        (
            "GET",
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
            Framing::Empty,
        ),
        (
            "GET",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
            Framing::Chunked,
        ),
        (
            "GET",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\n",
            Framing::UntilClose,
        ),
        ("GET", "HTTP/1.0 200 OK\r\n\r\n", Framing::UntilClose),
    ] {
        assert_eq!(
            response_framing(method, &response(head)),
            Ok(want),
            "{head:?}"
        );
    }
    let both =
        response("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\n");
    assert!(response_framing("GET", &both).is_err());
}

/// The data, the trailer block and the bytes after the body.
type Decoded = (Vec<u8>, Option<HeaderBlock>, Vec<u8>);

/// Feeds `body` to a decoder in pieces of `step` bytes, as a connection
/// would, and returns the data, the trailer block and what was left over.
fn decode_in_steps(body: &[u8], step: usize) -> Result<Decoded, Error> {
    let mut decoder = Chunked::new();
    let mut data = Vec::new();
    let mut pending: Vec<u8> = Vec::new();
    let mut forwarded = Vec::new();
    for piece in body.chunks(step) {
        pending.extend_from_slice(piece);
        let Progress { consumed, end } = decoder.decode(&pending, &mut data)?;
        forwarded.extend_from_slice(&pending[..consumed]);
        pending.drain(..consumed);
        if let Some(trailers) = end {
            assert_eq!(forwarded, body[..forwarded.len()]);
            return Ok((data, trailers, pending));
        }
    }
    Err(Error::Malformed("the body did not end"))
}

#[test]
fn removes_the_transfer_coding_at_any_split() {
    let body = b"5\r\nhello\r\n1;name=\"v\"\r\n \r\n0\r\n\r\nNEXT";
    for step in 1..=body.len() {
        let (data, trailers, rest) = decode_in_steps(body, step).unwrap();
        assert_eq!(data, b"hello ");
        assert_eq!(trailers, None);
        assert!(b"NEXT".starts_with(&rest), "{step}");
    }
}

#[test]
fn gives_the_trailer_block_unchanged() {
    let body = b"3\r\nabc\r\n0\r\nDigest: x\r\nX-T: y\r\n\r\n";
    for step in 1..=body.len() {
        let (data, trailers, _) = decode_in_steps(body, step).unwrap();
        assert_eq!(data, b"abc");
        assert_eq!(
            trailers,
            Some(HeaderBlock::from_bytes(
                b"Digest: x\r\nX-T: y\r\n\r\n".to_vec()
            ))
        );
    }
}

/// The last chunk is taken only with all that follows it, so that a caller
/// that forwards what was taken never sends a part of the body's end.
#[test]
fn leaves_the_last_chunk_until_the_body_has_ended() {
    let data = b"3\r\nabc\r\n";
    for end in ["0\r\n\r\n", "00;x=y\r\n\r\n", "0\r\nX-T: y\r\n\r\n"] {
        let body = [data, end.as_bytes()].concat();
        for cut in data.len()..body.len() {
            let mut decoder = Chunked::new();
            let part = decoder.decode(&body[..cut], &mut Vec::new()).unwrap();
            assert_eq!(
                (part.consumed, part.end),
                (data.len(), None),
                "{end:?} {cut}"
            );
            let rest = decoder
                .decode(&body[data.len()..], &mut Vec::new())
                .unwrap();
            assert_eq!(rest.consumed, end.len(), "{end:?} {cut}");
            assert!(rest.end.is_some(), "{end:?} {cut}");
        }
    }
}

#[test]
fn refuses_malformed_chunking() {
    for body in [
        &b"x\r\n"[..],
        b"\r\n",
        b"5\r\nhelloXX",
        b"5 x\r\n",
        b"11111111111111111\r\n",
        b"fffffffffffffffff\r\n",
        b"0\r\nBad Name: x\r\n\r\n",
    ] {
        let got = decode_in_steps(body, body.len());
        assert!(
            matches!(got, Err(Error::Malformed(_))),
            "{:?}: {got:?}",
            String::from_utf8_lossy(body)
        );
    }
    let long = vec![b'1'; 5000];
    assert!(Chunked::new().decode(&long, &mut Vec::new()).is_err());
}

#[test]
fn takes_a_huge_chunk_size_without_buffering() {
    let mut decoder = Chunked::new();
    let mut data = Vec::new();
    let p = decoder
        .decode(b"ffffffffffffffff\r\nab", &mut data)
        .unwrap();
    assert_eq!((p.consumed, data.as_slice()), (20, &b"ab"[..]));
}
