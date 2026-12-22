// SPDX-License-Identifier: GPL-3.0-or-later
//
// lorikeet-fairplay: sender side of the FairPlay SAP (FPSAP) handshake used
// by AirPlay screen mirroring, plus stream-key wrapping.
//
// Origin: Rust port of the open-source Go implementation in doubletake
// (internal/airplay/fairplay*.go, fpsap*.go; LGPL-3.0, conveyed here under
// GPL-3.0-or-later as LGPL-3.0 section 2 permits), which itself descends from
// the community playfair / rustplay (GPL-3.0) reverse-engineering work. Golden
// vectors in tests/vectors.rs are taken from doubletake's test suite.
//
// No Apple binary was decompiled for this crate and no Apple binaries or keys
// are shipped; the constants are the algorithm tables already published in
// those open-source implementations.
//
// This program is free software: you can redistribute it and/or modify it
// under the terms of the GNU General Public License as published by the Free
// Software Foundation, either version 3 of the License, or (at your option)
// any later version. It is distributed WITHOUT ANY WARRANTY; see
// <https://www.gnu.org/licenses/>.

mod fpsap;
mod hash;
mod message;
mod tables;

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes::Aes128;
use hmac::{Hmac, Mac};
use rand::RngCore;
use sha1::Sha1;
use sha2::{Digest, Sha512};

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum FpError {
    #[error("FPLY record length {got}, want {want}")]
    Length { got: usize, want: usize },
    #[error("malformed FPLY header")]
    Header,
    #[error("unsupported FairPlay mode {0}")]
    Mode(u8),
    #[error("FairPlay phase 2 has not completed")]
    NotReady,
}

/// Opaque FPSAP state shared by m1, m3 and stream-key wrapping.
#[derive(Clone)]
pub struct FpSession {
    local_sap: [u8; 128],
    done: Option<Phase2>,
}

#[derive(Clone)]
struct Phase2 {
    remote_sap: [u8; 128],
    m3: [u8; 164],
}

const M1_PAYLOAD: [u8; 4] = [0x02, 0x00, 0x03, 0xbb];
const M3_LABEL: [u8; 3] = [0x8f, 0x1a, 0x9c];
const EKEY_HEADER: [u8; 16] = *b"FPLY\x01\x02\x01\x00\x00\x00\x00\x3c\x00\x00\x00\x00";

fn record(msg_type: u8, payload_len: usize) -> Vec<u8> {
    let mut r = vec![0u8; 12 + payload_len];
    r[..4].copy_from_slice(b"FPLY");
    r[4..8].copy_from_slice(&[3, 1, msg_type, 0]);
    r[8..12].copy_from_slice(&(payload_len as u32).to_be_bytes());
    r
}

fn check_record(r: &[u8], msg_type: u8, payload_len: usize) -> Result<(), FpError> {
    if r.len() != 12 + payload_len {
        return Err(FpError::Length {
            got: r.len(),
            want: 12 + payload_len,
        });
    }
    if r[..12] != record(msg_type, payload_len)[..12] {
        return Err(FpError::Header);
    }
    Ok(())
}

fn mode(m: u8) -> Result<usize, FpError> {
    let m = m as usize;
    (m < message::MODES)
        .then_some(m)
        .ok_or(FpError::Mode(m as u8))
}

fn arr<const N: usize>(s: &[u8]) -> [u8; N] {
    s.try_into().expect("caller slices exact length")
}

/// Starts a session; returns it and the 16-byte body for the first `POST /fp-setup`.
pub fn fp_setup_phase1() -> (FpSession, Vec<u8>) {
    let mut local_sap = [0u8; 128];
    local_sap[1] = 1;
    rand::rngs::OsRng.fill_bytes(&mut local_sap[2..]);
    let mut m1 = record(1, M1_PAYLOAD.len());
    m1[12..].copy_from_slice(&M1_PAYLOAD);
    (
        FpSession {
            local_sap,
            done: None,
        },
        m1,
    )
}

/// Consumes the receiver's m2 (142 bytes) and returns m3 (164 bytes) for the
/// second `POST /fp-setup`.
pub fn fp_setup_phase2(s: &mut FpSession, reply1: &[u8]) -> Result<Vec<u8>, FpError> {
    check_record(reply1, 2, 130)?;
    if reply1[12] != 2 {
        return Err(FpError::Header);
    }
    let mode_byte = reply1[13];
    let m = mode(mode_byte)?;
    let remote_sap = message::decrypt(m, &arr(&reply1[14..142]));

    let mut m3 = record(3, 152);
    m3[12] = mode_byte;
    m3[13..16].copy_from_slice(&M3_LABEL);
    m3[16..144].copy_from_slice(&message::encrypt(m, &s.local_sap));
    m3[144..].copy_from_slice(&fpsap::exchange(&s.local_sap, &remote_sap));
    s.done = Some(Phase2 {
        remote_sap,
        m3: arr(&m3),
    });
    Ok(m3)
}

fn phase2(s: &FpSession) -> Result<&Phase2, FpError> {
    s.done.as_ref().ok_or(FpError::NotReady)
}

fn wrapping_cipher(p: &Phase2) -> Aes128 {
    // m3 was built by us, so its mode byte is valid.
    let sender_sap = message::decrypt(p.m3[12] as usize, &arr(&p.m3[16..144]));
    Aes128::new(&fpsap::wrapping_key(&p.remote_sap, &sender_sap).into())
}

/// Checks the receiver's m4 (32 bytes) echoes the 20-byte tail of our m3.
pub fn fp_confirm_m4(_s: &FpSession, m3: &[u8], m4: &[u8]) -> Result<(), FpError> {
    check_record(m4, 4, 20)?;
    if m3.len() != 164 {
        return Err(FpError::Length {
            got: m3.len(),
            want: 164,
        });
    }
    if m4[12..] != m3[144..] {
        return Err(FpError::Header);
    }
    Ok(())
}

/// Recovers the raw 16-byte stream key from a 72-byte ekey record.
///
/// The result is **unauthenticated**: the ekey HMAC (bytes 36..56) is not
/// checked, so a tampered ekey yields a wrong key rather than an error.
/// Key material (SAPs, raw keys) is not zeroized on drop.
pub fn decrypt_stream_key(s: &FpSession, ekey: &[u8]) -> Result<[u8; 16], FpError> {
    let p = phase2(s)?;
    if ekey.len() != 72 {
        return Err(FpError::Length {
            got: ekey.len(),
            want: 72,
        });
    }
    let mut block = aes::Block::clone_from_slice(&ekey[56..72]);
    wrapping_cipher(p).decrypt_block(&mut block);
    Ok(std::array::from_fn(|i| block[i] ^ ekey[16 + i]))
}

/// Wraps `raw_key` into the 72-byte ekey record sent in the RTSP SETUP.
pub fn encrypt_stream_key(s: &FpSession, raw_key: &[u8; 16]) -> Result<[u8; 72], FpError> {
    let mut mask = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut mask);
    wrap_with_mask(s, raw_key, &mask)
}

fn wrap_with_mask(s: &FpSession, raw_key: &[u8; 16], mask: &[u8; 16]) -> Result<[u8; 72], FpError> {
    let p = phase2(s)?;
    let mut ekey = [0u8; 72];
    ekey[..16].copy_from_slice(&EKEY_HEADER);
    ekey[16..32].copy_from_slice(mask);
    ekey[32..36].copy_from_slice(&16u32.to_be_bytes());
    let mut block = aes::Block::from(std::array::from_fn::<u8, 16, _>(|i| raw_key[i] ^ mask[i]));
    wrapping_cipher(p).encrypt_block(&mut block);
    ekey[56..].copy_from_slice(&block);

    let mut mac =
        <Hmac<Sha1> as Mac>::new_from_slice(&fpsap::descriptor(&s.local_sap, &p.remote_sap))
            .expect("HMAC accepts any key length");
    mac.update(&ekey[..36]);
    mac.update(raw_key);
    ekey[36..56].copy_from_slice(&mac.finalize().into_bytes());
    Ok(ekey)
}

/// Stream master key: the raw FairPlay key, or `SHA-512(raw || secret)[..16]`
/// when pair-verify requested mixing (`Some` non-empty pair-verify secret).
pub fn derive_stream_master_key(raw_key: &[u8; 16], mix_secret: Option<&[u8]>) -> [u8; 16] {
    match mix_secret {
        Some(secret) if !secret.is_empty() => arr(&Sha512::new()
            .chain_update(raw_key)
            .chain_update(secret)
            .finalize()[..16]),
        _ => *raw_key,
    }
}

/// Internals exposed only for golden-vector tests. Not a stable API.
#[doc(hidden)]
pub mod internals {
    use super::*;
    pub use crate::fpsap::{descriptor, exchange, wrapping_key};
    pub use crate::hash::{md5_compress, sap_hash, words_le, words_to_be, Mutation};

    pub fn decrypt_message(mode: u8, body: &[u8; 128]) -> Result<[u8; 128], FpError> {
        Ok(message::decrypt(super::mode(mode)?, body))
    }
    pub fn encrypt_message(mode: u8, body: &[u8; 128]) -> Result<[u8; 128], FpError> {
        Ok(message::encrypt(super::mode(mode)?, body))
    }
    pub fn session_with_local_sap(local_sap: [u8; 128]) -> FpSession {
        FpSession {
            local_sap,
            done: None,
        }
    }
    pub fn wrap_with_mask(
        s: &FpSession,
        raw_key: &[u8; 16],
        mask: &[u8; 16],
    ) -> Result<[u8; 72], FpError> {
        super::wrap_with_mask(s, raw_key, mask)
    }
}

/// The four m2 records a FairPlay v3 receiver answers with, one per mode (from the
/// playfair / UxPlay lineage). All four carry the same receiver SAP.
const REPLIES: &[u8; 4 * 142] = include_bytes!("replies.bin");

/// Receiver side: the 142-byte m2 for a sender's 16-byte m1.
pub fn receiver_setup(m1: &[u8]) -> Result<Vec<u8>, FpError> {
    check_record(m1, 1, 4)?;
    let m = mode(m1[14])?;
    Ok(REPLIES[m * 142..(m + 1) * 142].to_vec())
}

/// Receiver side: takes m3, returns m4 and the session that decrypts the sender's ekey.
pub fn receiver_handshake(m3: &[u8]) -> Result<(Vec<u8>, FpSession), FpError> {
    check_record(m3, 3, 152)?;
    let m = mode(m3[12])?;
    let remote_sap = message::decrypt(m, &arr(&REPLIES[m * 142 + 14..(m + 1) * 142]));
    let mut m4 = record(4, 20);
    m4[12..].copy_from_slice(&m3[144..]);
    let session = FpSession {
        // Only the sender's own wrap/HMAC path reads this; a receiver never wraps.
        local_sap: [0; 128],
        done: Some(Phase2 {
            remote_sap,
            m3: arr(m3),
        }),
    };
    Ok((m4, session))
}
