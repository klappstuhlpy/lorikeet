// SPDX-License-Identifier: GPL-3.0-or-later
//! Media key derivation and the receiver feature bits that select it.
//!
//! Derivations as in research/doubletake mirror.go (`deriveVideoKeys`, `deriveChaChaKey`) and
//! research/rustplay crates/core/src/crypto/stream.rs (`data_stream_key`, `event_keys`).
use hkdf::Hkdf;
use sha2::{Digest, Sha512};

/// Feature 14: FairPlay SAP (`/fp-setup`).
pub const FEATURE_FAIRPLAY: u64 = 1 << 14;
/// Feature 59: audio SETUP uses `streamConnections` dictionaries.
pub const FEATURE_STREAM_CONNECTIONS: u64 = 1 << 59;
/// SupportsCoreUtilsPairingAndEncryption: media is ChaCha20-Poly1305 keyed from pair-verify.
pub const CORE_UTILS_MASK: u64 = 1 << 38 | 1 << 43 | 1 << 46 | 1 << 48;

/// Legacy AES-CTR video key and IV: `SHA-512("AirPlayStreamKey<id>" || shk)[..16]`, same with
/// `AirPlayStreamIV`.
pub fn video_aes_key_iv(shk: &[u8], stream_id: u64) -> ([u8; 16], [u8; 16]) {
    let h = |label: &str| -> [u8; 16] {
        let d = Sha512::new()
            .chain_update(format!("{label}{stream_id}"))
            .chain_update(shk)
            .finalize();
        d[..16].try_into().expect("SHA-512 is 64 bytes")
    };
    (h("AirPlayStreamKey"), h("AirPlayStreamIV"))
}

fn hkdf32(ikm: &[u8], salt: &[u8], info: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    Hkdf::<Sha512>::new(Some(salt), ikm)
        .expand(info, &mut out)
        .expect("32 bytes is a valid HKDF-SHA512 length");
    out
}

/// ChaCha20-Poly1305 key for the sender->receiver mirror data stream.
pub fn data_stream_key(shared: &[u8], stream_id: u64) -> [u8; 32] {
    hkdf32(
        shared,
        format!("DataStream-Salt{stream_id}").as_bytes(),
        b"DataStream-Output-Encryption-Key",
    )
}

/// Event channel keys as (read, write) for the sender: the receiver's requests are sealed
/// with the "Write" key, our replies with the "Read" key.
pub fn event_keys(shared: &[u8]) -> ([u8; 32], [u8; 32]) {
    (
        hkdf32(shared, b"Events-Salt", b"Events-Write-Encryption-Key"),
        hkdf32(shared, b"Events-Salt", b"Events-Read-Encryption-Key"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_key_uses_decimal_stream_id_prefix() {
        let (k, iv) = video_aes_key_iv(&[7u8; 16], 42);
        let want = Sha512::new()
            .chain_update(b"AirPlayStreamKey42")
            .chain_update([7u8; 16])
            .finalize();
        assert_eq!(k[..], want[..16]);
        assert_ne!(k, iv);
    }

    #[test]
    fn data_stream_key_depends_on_stream_id() {
        assert_ne!(data_stream_key(&[1; 32], 1), data_stream_key(&[1; 32], 2));
        let (r, w) = event_keys(&[1; 32]);
        assert_ne!(r, w);
    }
}
