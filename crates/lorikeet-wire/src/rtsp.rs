use crate::{WireError, MAX_BODY, MAX_HEADERS, MAX_HEADER_BYTES};

pub struct Request {
    pub method: String,
    pub uri: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    /// Always uses `RTSP/1.0` in the request line, including for `POST /pair-setup` etc.:
    /// AirPlay receivers accept it (doubletake and rustplay both send `POST /pair-setup RTSP/1.0`).
    /// Caller-supplied CSeq/Content-Length headers are dropped in favour of ours.
    pub fn encode(&self, cseq: u32) -> Vec<u8> {
        let mut s = format!("{} {} RTSP/1.0\r\nCSeq: {cseq}\r\n", self.method, self.uri);
        for (k, v) in &self.headers {
            if !k.eq_ignore_ascii_case("cseq") && !k.eq_ignore_ascii_case("content-length") {
                s.push_str(&format!("{k}: {v}\r\n"));
            }
        }
        s.push_str(&format!("Content-Length: {}\r\n\r\n", self.body.len()));
        let mut out = s.into_bytes();
        out.extend(&self.body);
        out
    }
}

/// `Ok(None)` = need more bytes. On success returns the response and bytes consumed.
pub fn decode_response(buf: &[u8]) -> Result<Option<(Response, usize)>, WireError> {
    let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return if buf.len() > MAX_HEADER_BYTES {
            Err(WireError::HeaderTooLarge)
        } else {
            Ok(None)
        };
    };
    if end > MAX_HEADER_BYTES {
        return Err(WireError::HeaderTooLarge);
    }
    let head = std::str::from_utf8(&buf[..end]).map_err(|_| WireError::BadHeader)?;
    let mut lines = head.split("\r\n");
    let mut parts = lines.next().unwrap_or("").splitn(3, ' ');
    let ver = parts.next().unwrap_or("");
    if !(ver.starts_with("RTSP/") || ver.starts_with("HTTP/")) {
        return Err(WireError::BadStatusLine);
    }
    let status = parts
        .next()
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or(WireError::BadStatusLine)?;
    let mut headers = Vec::new();
    let mut len: Option<usize> = None;
    for line in lines {
        if headers.len() >= MAX_HEADERS {
            return Err(WireError::TooManyHeaders);
        }
        let (k, v) = line.split_once(':').ok_or(WireError::BadHeader)?;
        let (k, v) = (k.trim(), v.trim());
        if k.is_empty() {
            return Err(WireError::BadHeader);
        }
        if k.eq_ignore_ascii_case("content-length") {
            let n: usize = v.parse().map_err(|_| WireError::BadContentLength)?;
            if n > MAX_BODY {
                return Err(WireError::BodyTooLarge);
            }
            if len.is_some_and(|p| p != n) {
                return Err(WireError::BadContentLength);
            }
            len = Some(n);
        }
        headers.push((k.to_string(), v.to_string()));
    }
    let (start, n) = (end + 4, len.unwrap_or(0));
    let Some(body) = buf.get(start..start + n) else {
        return Ok(None);
    };
    Ok(Some((
        Response {
            status,
            headers,
            body: body.to_vec(),
        },
        start + n,
    )))
}
