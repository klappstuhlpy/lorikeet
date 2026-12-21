// SPDX-License-Identifier: GPL-3.0-or-later
//! RTSP control connection, optionally HAP-encrypted after pair-verify, and the minimal
//! request parser used by the receiver event channel (and the fake receiver).
//!
//! HAP framing (research/doubletake client.go `encrypt` / `readEncryptedFrame`): plaintext is
//! cut into chunks of at most 1024 bytes; each goes out as LE16 length || ChaCha20-Poly1305
//! ciphertext || tag, with the length bytes as associated data and nonce = 4 zero bytes ||
//! LE64(counter); read and write counters start at 0.
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::ChaCha20Poly1305;
use lorikeet_pairing::{PairError, Transport};
use lorikeet_wire::{
    decode_response, Request, Response, WireError, MAX_BODY, MAX_HEADERS, MAX_HEADER_BYTES,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::AirPlayError;

pub const USER_AGENT: &str = "AirPlay/935.7.1";
const MAX_FRAME: usize = 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) struct Hap {
    seal: ChaCha20Poly1305,
    open: ChaCha20Poly1305,
    wn: u64,
    rn: u64,
}

fn nonce(n: u64) -> chacha20poly1305::Nonce {
    let mut b = [0u8; 12];
    b[4..].copy_from_slice(&n.to_le_bytes());
    b.into()
}

impl Hap {
    pub fn new(write_key: &[u8; 32], read_key: &[u8; 32]) -> Self {
        Self {
            seal: ChaCha20Poly1305::new(write_key.into()),
            open: ChaCha20Poly1305::new(read_key.into()),
            wn: 0,
            rn: 0,
        }
    }

    pub fn seal(&mut self, plain: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(plain.len() + plain.len() / MAX_FRAME * 18 + 18);
        for chunk in plain.chunks(MAX_FRAME) {
            let aad = (chunk.len() as u16).to_le_bytes();
            let mut buf = chunk.to_vec();
            let tag = self
                .seal
                .encrypt_in_place_detached(&nonce(self.wn), &aad, &mut buf)
                .expect("1 KiB chunk");
            self.wn += 1;
            out.extend_from_slice(&aad);
            out.extend_from_slice(&buf);
            out.extend_from_slice(&tag);
        }
        out
    }

    /// Moves every complete frame from `raw` into `plain`.
    pub fn open(&mut self, raw: &mut Vec<u8>, plain: &mut Vec<u8>) -> Result<(), AirPlayError> {
        let mut at = 0;
        while raw.len() - at >= 2 {
            let len = u16::from_le_bytes([raw[at], raw[at + 1]]) as usize;
            if len == 0 || len > MAX_FRAME {
                return Err(AirPlayError::Protocol(format!(
                    "bad encrypted frame length {len}"
                )));
            }
            let Some(frame) = raw.get(at + 2..at + 2 + len + 16) else {
                break;
            };
            let (ct, tag) = frame.split_at(len);
            let mut buf = ct.to_vec();
            self.open
                .decrypt_in_place_detached(&nonce(self.rn), &raw[at..at + 2], &mut buf, tag.into())
                .map_err(|_| {
                    AirPlayError::Protocol("encrypted frame failed authentication".into())
                })?;
            self.rn += 1;
            plain.extend_from_slice(&buf);
            at += 2 + len + 16;
        }
        raw.drain(..at);
        Ok(())
    }
}

/// Reads until `decode` yields a message. Disconnects and malformed input are errors.
pub(crate) async fn read_message<T, R: AsyncRead + Unpin>(
    io: &mut R,
    hap: &mut Option<Hap>,
    raw: &mut Vec<u8>,
    plain: &mut Vec<u8>,
    decode: impl Fn(&[u8]) -> Result<Option<(T, usize)>, WireError>,
) -> Result<T, AirPlayError> {
    let mut tmp = [0u8; 8192];
    loop {
        if let Some((m, n)) = decode(plain).map_err(|e| AirPlayError::Protocol(e.to_string()))? {
            plain.drain(..n);
            return Ok(m);
        }
        let n = io
            .read(&mut tmp)
            .await
            .map_err(|e| AirPlayError::Disconnected(e.to_string()))?;
        if n == 0 {
            return Err(AirPlayError::Disconnected("connection closed".into()));
        }
        match hap {
            Some(h) => {
                raw.extend_from_slice(&tmp[..n]);
                h.open(raw, plain)?;
            }
            None => plain.extend_from_slice(&tmp[..n]),
        }
    }
}

pub(crate) async fn write_message<W: AsyncWrite + Unpin>(
    io: &mut W,
    hap: &mut Option<Hap>,
    msg: &[u8],
) -> Result<(), AirPlayError> {
    let wire = match hap {
        Some(h) => h.seal(msg),
        None => msg.to_vec(),
    };
    io.write_all(&wire)
        .await
        .map_err(|e| AirPlayError::Disconnected(e.to_string()))
}

/// First address (IPv4 sorted first by discovery) that accepts a TCP connection.
pub(crate) async fn connect_any(addrs: &[IpAddr], port: u16) -> Result<TcpStream, AirPlayError> {
    let mut v4_first = addrs.to_vec();
    v4_first.sort_by_key(|a| a.is_ipv6());
    let mut last = AirPlayError::NoAddress;
    for ip in v4_first {
        match tokio::time::timeout(
            CONNECT_TIMEOUT,
            TcpStream::connect(SocketAddr::new(ip, port)),
        )
        .await
        {
            Ok(Ok(s)) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Ok(Err(e)) => last = AirPlayError::Connect(format!("{ip}: {e}")),
            Err(_) => last = AirPlayError::Connect(format!("{ip}: timed out")),
        }
    }
    Err(last)
}

pub(crate) struct Control {
    io: TcpStream,
    hap: Option<Hap>,
    raw: Vec<u8>,
    plain: Vec<u8>,
    cseq: u32,
}

impl Control {
    pub fn new(io: TcpStream) -> Self {
        Self {
            io,
            hap: None,
            raw: Vec::new(),
            plain: Vec::new(),
            cseq: 0,
        }
    }

    pub fn peer(&self) -> Result<SocketAddr, AirPlayError> {
        self.io
            .peer_addr()
            .map_err(|e| AirPlayError::Connect(e.to_string()))
    }

    pub fn local_ip(&self) -> Result<IpAddr, AirPlayError> {
        self.io
            .local_addr()
            .map(|a| a.ip())
            .map_err(|e| AirPlayError::Connect(e.to_string()))
    }

    /// Switches to HAP framing (keys named from the sender's side).
    pub fn encrypt(&mut self, write_key: &[u8; 32], read_key: &[u8; 32]) {
        self.hap = Some(Hap::new(write_key, read_key));
    }

    /// One request/response; the whole exchange is bounded by `timeout`.
    pub async fn request(
        &mut self,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        content_type: Option<&str>,
        body: Vec<u8>,
        timeout: Duration,
    ) -> Result<Response, AirPlayError> {
        self.cseq += 1;
        let mut h: Vec<(String, String)> = vec![("User-Agent".into(), USER_AGENT.into())];
        h.extend(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        if let Some(ct) = content_type.filter(|_| !body.is_empty()) {
            h.push(("Content-Type".into(), ct.into()));
        }
        let msg = Request {
            method: method.into(),
            uri: uri.into(),
            headers: h,
            body,
        }
        .encode(self.cseq);
        let enc = if self.hap.is_some() {
            "encrypted"
        } else {
            "plain"
        };
        let exchange = async {
            write_message(&mut self.io, &mut self.hap, &msg).await?;
            read_message(
                &mut self.io,
                &mut self.hap,
                &mut self.raw,
                &mut self.plain,
                decode_response,
            )
            .await
        };
        // Bring-up trace: method, path, status and sizes only; bodies carry key material.
        let level = if uri == "/feedback" {
            log::Level::Trace
        } else {
            log::Level::Debug
        };
        log::log!(level, "-> {method} {uri} ({} body bytes, {enc})", msg.len());
        let r = tokio::time::timeout(timeout, exchange)
            .await
            .map_err(|_| {
                AirPlayError::Disconnected(format!("{method} {uri}: no answer within {timeout:?}"))
            })
            .and_then(|r| r);
        match &r {
            Ok(resp) => log::log!(
                level,
                "<- {method} {uri}: {} ({} body bytes)",
                resp.status,
                resp.body.len()
            ),
            Err(e) => log::debug!("<- {method} {uri}: {e}"),
        }
        r
    }

    /// Like [`request`](Self::request) but anything except 200 is an error naming the step.
    pub async fn call(
        &mut self,
        what: &'static str,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        content_type: Option<&str>,
        body: Vec<u8>,
    ) -> Result<Response, AirPlayError> {
        let r = self
            .request(method, uri, headers, content_type, body, REQUEST_TIMEOUT)
            .await?;
        if r.status != 200 {
            return Err(AirPlayError::Status {
                what,
                status: r.status,
            });
        }
        Ok(r)
    }
}

pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Pairing requests over a control connection, with the HKP headers the receiver expects.
pub(crate) struct PairTransport<'a> {
    pub ctl: &'a mut Control,
    pub hkp: u8,
    pub client_id: &'a str,
}

impl Transport for PairTransport<'_> {
    async fn post(
        &mut self,
        path: &str,
        content_type: &str,
        body: Vec<u8>,
    ) -> Result<Vec<u8>, PairError> {
        let hkp = self.hkp.to_string();
        let mut headers = vec![
            ("X-Apple-HKP", hkp.as_str()),
            ("X-Apple-Client-Name", client_name()),
        ];
        if !self.client_id.is_empty() {
            headers.push(("X-Apple-Client-ID", self.client_id));
        }
        if path == "/pair-verify" {
            // Requests key mixing (stream master key = SHA-512(fp key || shared)[..16]).
            headers.push(("X-Apple-PD", "1"));
        }
        if path == "/pair-pin-start" {
            headers.push(("X-Apple-SupportedPINLengths", "4"));
        }
        let r = self
            .ctl
            .request(
                "POST",
                path,
                &headers,
                Some(content_type),
                body,
                REQUEST_TIMEOUT,
            )
            .await
            .map_err(|e| PairError::Transport(e.to_string()))?;
        match r.status {
            200 => Ok(r.body),
            453 if path == "/pair-pin-start" => Ok(Vec::new()),
            s => Err(PairError::Transport(format!("{path}: {HTTP_MARK}{s}"))),
        }
    }
}

const HTTP_MARK: &str = "HTTP status ";

/// The status code of a `PairTransport` HTTP error (other transport errors give `None`).
pub(crate) fn http_status(msg: &str) -> Option<u16> {
    msg.rsplit_once(HTTP_MARK)?.1.parse().ok()
}

pub(crate) fn client_name() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        std::env::var("COMPUTERNAME")
            .ok()
            .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_graphic() || c == ' '))
            .unwrap_or_else(|| "Lorikeet".into())
    })
}

/// An RTSP/HTTP request as the receiver sends them on the event channel.
#[derive(Debug)]
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) struct InRequest {
    pub method: String,
    pub uri: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl InRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Request counterpart of `lorikeet_wire::decode_response`, with the same bounds.
pub(crate) fn decode_request(buf: &[u8]) -> Result<Option<(InRequest, usize)>, WireError> {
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
    let mut first = lines.next().unwrap_or("").split(' ');
    let (Some(method), Some(uri), Some(_ver)) = (first.next(), first.next(), first.next()) else {
        return Err(WireError::BadStatusLine);
    };
    let mut headers = Vec::new();
    let mut len = 0usize;
    for line in lines {
        if headers.len() >= MAX_HEADERS {
            return Err(WireError::TooManyHeaders);
        }
        let (k, v) = line.split_once(':').ok_or(WireError::BadHeader)?;
        let (k, v) = (k.trim(), v.trim());
        if k.eq_ignore_ascii_case("content-length") {
            len = v.parse().map_err(|_| WireError::BadContentLength)?;
            if len > MAX_BODY {
                return Err(WireError::BodyTooLarge);
            }
        }
        headers.push((k.to_string(), v.to_string()));
    }
    let Some(body) = buf.get(end + 4..end + 4 + len) else {
        return Ok(None);
    };
    let req = InRequest {
        method: method.into(),
        uri: uri.into(),
        headers,
        body: body.to_vec(),
    };
    Ok(Some((req, end + 4 + len)))
}

/// Minimal 200 reply echoing CSeq.
pub(crate) fn ok_reply(req: &InRequest, content_type: Option<&str>, body: &[u8]) -> Vec<u8> {
    let mut s = String::from("RTSP/1.0 200 OK\r\n");
    if let Some(c) = req.header("CSeq") {
        s.push_str(&format!("CSeq: {c}\r\n"));
    }
    if let Some(ct) = content_type {
        s.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    s.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    let mut out = s.into_bytes();
    out.extend_from_slice(body);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hap_round_trip_across_frame_boundaries() {
        let (k1, k2) = ([1u8; 32], [2u8; 32]);
        let mut tx = Hap::new(&k1, &k2);
        let mut rx = Hap::new(&k2, &k1);
        let msg: Vec<u8> = (0..3000u32).map(|i| i as u8).collect();
        let wire = tx.seal(&msg);
        let (mut raw, mut plain) = (Vec::new(), Vec::new());
        for b in wire.chunks(7) {
            raw.extend_from_slice(b);
            rx.open(&mut raw, &mut plain).unwrap();
        }
        assert_eq!(plain, msg);
        assert!(raw.is_empty());
    }

    #[test]
    fn hap_rejects_tampering_and_bad_lengths() {
        let mut tx = Hap::new(&[1; 32], &[2; 32]);
        let mut rx = Hap::new(&[2; 32], &[1; 32]);
        let mut wire = tx.seal(b"hello");
        wire[3] ^= 1;
        assert!(rx.open(&mut wire, &mut Vec::new()).is_err());
        assert!(rx.open(&mut vec![0, 0, 1], &mut Vec::new()).is_err());
        assert!(rx.open(&mut vec![0xff, 0xff], &mut Vec::new()).is_err());
    }

    #[test]
    fn request_parser_bounds() {
        let (r, n) =
            decode_request(b"POST /command RTSP/1.0\r\nCSeq: 3\r\nContent-Length: 2\r\n\r\nhiX")
                .unwrap()
                .unwrap();
        assert_eq!(
            (r.method.as_str(), r.uri.as_str(), r.body.as_slice(), n),
            ("POST", "/command", &b"hi"[..], 56)
        );
        assert!(decode_request(b"GARBAGE\r\n\r\n").is_err());
        assert!(decode_request(b"A B C\r\nContent-Length: 99999999999\r\n\r\n").is_err());
        assert!(decode_request(b"A B C\r\nContent-Length: 5\r\n\r\nab")
            .unwrap()
            .is_none());
        assert!(decode_request(&vec![b'a'; MAX_HEADER_BYTES + 1]).is_err());
    }
}
