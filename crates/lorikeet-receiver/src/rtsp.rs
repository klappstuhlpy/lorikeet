//! The server half of RTSP/HTTP framing (`lorikeet-wire` has the client half).
use std::io;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const MAX_HEAD: usize = 16 * 1024;
/// Everything a mirroring sender posts is a few hundred bytes of plist.
const MAX_BODY: usize = 64 * 1024;

pub struct Request {
    pub method: String,
    pub uri: String,
    pub version: String,
    pub cseq: Option<String>,
    pub content_type: String,
    pub body: Vec<u8>,
}

fn bad() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

/// Reads one request; `buf` keeps what already arrived of the next. `Ok(None)` is a clean end.
pub async fn read(stream: &mut TcpStream, buf: &mut Vec<u8>) -> io::Result<Option<Request>> {
    loop {
        let head = buf.windows(4).position(|w| w == b"\r\n\r\n");
        if let Some(end) = head.filter(|e| *e <= MAX_HEAD) {
            let text = std::str::from_utf8(&buf[..end]).map_err(|_| bad())?;
            let mut lines = text.split("\r\n");
            let mut first = lines.next().unwrap_or("").split(' ');
            let (Some(method), Some(uri), Some(version)) =
                (first.next(), first.next(), first.next())
            else {
                return Err(bad());
            };
            let (mut cseq, mut content_type, mut len) = (None, String::new(), 0);
            for line in lines {
                let (k, v) = line.split_once(':').ok_or_else(bad)?;
                let v = v.trim();
                match k.to_ascii_lowercase().as_str() {
                    "cseq" => cseq = Some(v.to_string()),
                    "content-type" => content_type = v.to_string(),
                    "content-length" => len = v.parse().map_err(|_| bad())?,
                    _ => {}
                }
            }
            if len > MAX_BODY {
                return Err(bad());
            }
            if let Some(body) = buf.get(end + 4..end + 4 + len) {
                let req = Request {
                    method: method.into(),
                    uri: uri.into(),
                    version: version.into(),
                    cseq,
                    content_type,
                    body: body.to_vec(),
                };
                buf.drain(..end + 4 + len);
                return Ok(Some(req));
            }
        } else if buf.len() > MAX_HEAD {
            return Err(bad());
        }
        if stream.read_buf(buf).await? == 0 {
            return Ok(None);
        }
    }
}

pub struct Reply {
    pub status: &'static str,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn ok() -> Self {
        Reply {
            status: "200 OK",
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn status(status: &'static str) -> Self {
        Reply {
            status,
            ..Reply::ok()
        }
    }

    pub fn data(content_type: &str, body: Vec<u8>) -> Self {
        Reply {
            headers: vec![("Content-Type", content_type.into())],
            body,
            ..Reply::ok()
        }
    }
}

pub async fn write(stream: &mut TcpStream, req: &Request, reply: Reply) -> io::Result<()> {
    let mut head = format!(
        "{} {}\r\nServer: AirTunes/220.68\r\n",
        req.version, reply.status
    );
    if let Some(c) = &req.cseq {
        head.push_str(&format!("CSeq: {c}\r\n"));
    }
    for (k, v) in &reply.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n\r\n", reply.body.len()));
    let mut out = head.into_bytes();
    out.extend(reply.body);
    stream.write_all(&out).await
}
