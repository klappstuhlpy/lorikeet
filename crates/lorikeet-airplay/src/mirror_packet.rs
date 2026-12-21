// SPDX-License-Identifier: GPL-3.0-or-later
//! Screen-mirroring data-channel packets: a 128-byte header (APScreenProtocolHeader) followed
//! by the payload.
//!
//! Layout as documented in research/doubletake mirror.go (`sendFrame`, `sendCodecFrame`,
//! `dataHeartbeatLoop`):
//!   [0..4]   payload size, little endian (includes the 16-byte tag for ChaCha20-Poly1305)
//!   [4]      type: 0 = video, 1 = codec config (avcC), 2 = heartbeat
//!   [5]      0x10 on an IDR access unit
//!   [6..8]   option: 0x16 0x01 for H.264 codec config, 0x1e 0x00 for heartbeat
//!   [8..16]  timestamp, 32.32 fixed point, little endian
//!   codec config only: f32 LE width/height at 16/20, 40/44 and 56/60 (encoded size, source
//!   and destination rects with zero origin)
//!   [40..48] timeline id on video packets (0 with NTP timing)
//! Only video payloads are encrypted; codec config and heartbeat are plaintext and do not
//! advance the cipher.
use aes::cipher::{KeyIvInit, StreamCipher as _};
use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::ChaCha20Poly1305;

pub const HEADER_LEN: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketKind {
    Video { keyframe: bool },
    CodecConfig { width: u32, height: u32 },
    Heartbeat,
}

/// Legacy video cipher: one AES-128-CTR keystream that runs across frames. doubletake's
/// `mirrorCipher` (caching the tail of a partial block for the next frame) produces exactly
/// this continuous keystream, which the receiver's `mirror_buffer_decrypt` expects.
pub type Ctr = ctr::Ctr128BE<aes::Aes128>;

pub fn new_ctr(key: &[u8; 16], iv: &[u8; 16]) -> Ctr {
    Ctr::new(key.into(), iv.into())
}

/// CoreUtils video cipher: ChaCha20-Poly1305, nonce = 4 zero bytes || LE64(frame counter),
/// header as associated data.
pub struct ChaChaStream {
    aead: ChaCha20Poly1305,
    counter: u64,
}

impl ChaChaStream {
    pub fn new(key: &[u8; 32]) -> Self {
        Self {
            aead: ChaCha20Poly1305::new(key.into()),
            counter: 0,
        }
    }
}

pub enum StreamCipher {
    Ctr(Box<Ctr>),
    ChaCha(ChaChaStream),
}

/// The 128-byte header for a payload of `size` bytes as sent (tag included).
pub fn header(kind: PacketKind, ntp_ts: u64, size: u32) -> [u8; HEADER_LEN] {
    let mut out = [0u8; HEADER_LEN];
    out[..4].copy_from_slice(&size.to_le_bytes());
    out[8..16].copy_from_slice(&ntp_ts.to_le_bytes());
    match kind {
        PacketKind::Video { keyframe } => out[5] = if keyframe { 0x10 } else { 0 },
        PacketKind::CodecConfig { width, height } => {
            out[4] = 1;
            out[6..8].copy_from_slice(&[0x16, 0x01]);
            for (w, h) in [(16, 20), (40, 44), (56, 60)] {
                out[w..w + 4].copy_from_slice(&(width as f32).to_le_bytes());
                out[h..h + 4].copy_from_slice(&(height as f32).to_le_bytes());
            }
        }
        PacketKind::Heartbeat => {
            out[4] = 2;
            out[6] = 0x1e;
        }
    }
    out
}

/// Builds one packet.
///
/// # Panics
/// If the payload (plus tag) does not fit the 32-bit size field; the session caps video at
/// 16 MiB and codec config at 64 KiB before calling.
pub fn encode_mirror_packet(
    kind: PacketKind,
    ntp_ts: u64,
    payload: &[u8],
    cipher: &mut StreamCipher,
) -> Vec<u8> {
    let mut body = payload.to_vec();
    let video = matches!(kind, PacketKind::Video { .. });
    let tag_len = if video && matches!(cipher, StreamCipher::ChaCha(_)) {
        16
    } else {
        0
    };
    let size = u32::try_from(payload.len() + tag_len)
        .expect("mirror payload exceeds the 32-bit size field");
    let hdr = header(kind, ntp_ts, size);
    if video {
        match cipher {
            StreamCipher::Ctr(c) => c.apply_keystream(&mut body),
            StreamCipher::ChaCha(c) => {
                let mut nonce = [0u8; 12];
                nonce[4..].copy_from_slice(&c.counter.to_le_bytes());
                c.counter += 1;
                let tag = c
                    .aead
                    .encrypt_in_place_detached(&nonce.into(), &hdr, &mut body)
                    .expect("payload far below the ChaCha20 length limit");
                body.extend_from_slice(&tag);
            }
        }
    }
    let mut out = hdr.to_vec();
    out.extend_from_slice(&body);
    out
}

/// True if the AVCC access unit (4-byte big-endian length prefixes) contains an IDR slice.
/// `None` if the length prefixes do not tile the buffer.
pub fn avcc_is_keyframe(mut au: &[u8]) -> Option<bool> {
    let mut idr = false;
    while !au.is_empty() {
        let len = u32::from_be_bytes(au.get(..4)?.try_into().ok()?) as usize;
        let nal = au.get(4..4usize.checked_add(len)?)?;
        idr |= nal.first().is_some_and(|b| b & 0x1f == 5);
        au = &au[4 + len..];
    }
    Some(idr)
}
