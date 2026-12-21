#![forbid(unsafe_code)]
//! Wire codecs for the AirPlay control channel: RTSP/HTTP framing, TLV8, binary plist.
mod plist_util;
mod rtsp;
mod tlv8;

pub use plist_util::{plist_from_bytes, plist_to_bytes};
pub use rtsp::{decode_response, Request, Response};
pub use tlv8::{tlv8_decode, tlv8_encode};

pub const MAX_BODY: usize = 16 * 1024 * 1024;
pub const MAX_HEADER_BYTES: usize = 64 * 1024;
pub const MAX_HEADERS: usize = 128;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum WireError {
    #[error("header section too large")]
    HeaderTooLarge,
    #[error("too many headers")]
    TooManyHeaders,
    #[error("body too large")]
    BodyTooLarge,
    #[error("malformed status line")]
    BadStatusLine,
    #[error("malformed header")]
    BadHeader,
    #[error("invalid Content-Length")]
    BadContentLength,
    #[error("truncated TLV8 item")]
    TruncatedTlv,
    #[error("plist: {0}")]
    Plist(String),
}
