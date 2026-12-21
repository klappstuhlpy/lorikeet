use lorikeet_wire::*;

#[test]
fn encode_has_cseq_and_content_length() {
    let r = Request {
        method: "SETUP".into(),
        uri: "rtsp://x/1".into(),
        headers: vec![("X-A".into(), "b".into())],
        body: b"hi".to_vec(),
    };
    let s = r.encode(7);
    let t = String::from_utf8_lossy(&s).to_string();
    assert!(t.starts_with("SETUP rtsp://x/1 RTSP/1.0\r\n"));
    assert!(t.contains("CSeq: 7\r\n"));
    assert!(t.contains("Content-Length: 2\r\n"));
    assert!(t.contains("X-A: b\r\n"));
    assert!(t.ends_with("\r\n\r\nhi"));
}

#[test]
fn half_response_needs_more() {
    assert_eq!(
        decode_response(b"RTSP/1.0 200 OK\r\nCSeq: 1\r\n").unwrap(),
        None
    );
    assert_eq!(
        decode_response(b"RTSP/1.0 200 OK\r\nContent-Length: 5\r\n\r\nhel").unwrap(),
        None
    );
}

#[test]
fn decodes_both_versions_case_insensitive_and_leaves_trailing() {
    let (r, n) =
        decode_response(b"HTTP/1.1 470 Conn\r\ncontent-length: 2\r\nCSEQ: 3\r\n\r\nokNEXT")
            .unwrap()
            .unwrap();
    assert_eq!((r.status, n, r.body.as_slice()), (470, 51, &b"ok"[..]));
    assert!(r
        .headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("cseq")));
    let (r, _) = decode_response(b"RTSP/1.0 200 OK\r\n\r\n")
        .unwrap()
        .unwrap();
    assert_eq!(r.status, 200);
}

#[test]
fn huge_content_length_rejected() {
    assert!(decode_response(b"RTSP/1.0 200 OK\r\nContent-Length: 99999999999\r\n\r\n").is_err());
    assert!(decode_response(b"RTSP/1.0 200 OK\r\nContent-Length: -1\r\n\r\n").is_err());
}

#[test]
fn caps_headers() {
    let mut b = b"RTSP/1.0 200 OK\r\n".to_vec();
    for i in 0..200 {
        b.extend(format!("H{i}: v\r\n").bytes());
    }
    b.extend(b"\r\n");
    assert_eq!(decode_response(&b), Err(WireError::TooManyHeaders));
    assert_eq!(
        decode_response(&vec![b'a'; 70_000]),
        Err(WireError::HeaderTooLarge)
    );
}

#[test]
fn bad_status_line() {
    assert!(decode_response(b"GARBAGE\r\n\r\n").is_err());
}

#[test]
fn plist_roundtrip_and_cap() {
    let v = plist::Value::Dictionary(
        [("a".to_string(), plist::Value::Integer(1.into()))]
            .into_iter()
            .collect(),
    );
    let b = plist_to_bytes(&v).unwrap();
    assert!(b.starts_with(b"bplist00"));
    assert_eq!(plist_from_bytes(&b).unwrap(), v);
    assert!(plist_from_bytes(&vec![0u8; 16 * 1024 * 1024 + 1]).is_err());
    assert!(plist_from_bytes(b"junk").is_err());
}
