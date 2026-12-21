// SPDX-License-Identifier: GPL-3.0-or-later
//! Mirror packet layout and stream ciphers. The AES-CTR case reuses the inputs of
//! research/doubletake client_cipher_test.go (TestMirrorCipherPreservesCachedKeystreamAcross-
//! SmallFrames): fragmented frames must equal one continuous AES-128-CTR keystream.
use aes::cipher::BlockEncrypt;
use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::ChaCha20Poly1305;
use lorikeet_airplay::{
    avcc_is_keyframe, encode_mirror_packet, new_ctr, ChaChaStream, PacketKind, StreamCipher,
    HEADER_LEN,
};

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes(b[..4].try_into().unwrap())
}

/// Independent reference: AES-128 block encryption of a big-endian 128-bit counter.
fn reference_ctr(key: [u8; 16], iv: [u8; 16], plain: &[u8]) -> Vec<u8> {
    let aes = aes::Aes128::new(&key.into());
    let mut ctr = u128::from_be_bytes(iv);
    let mut out = Vec::new();
    for chunk in plain.chunks(16) {
        let mut block = aes::Block::from(ctr.to_be_bytes());
        aes.encrypt_block(&mut block);
        out.extend(chunk.iter().zip(block.iter()).map(|(p, k)| p ^ k));
        ctr = ctr.wrapping_add(1);
    }
    out
}

#[test]
fn video_header_fields() {
    let mut c = StreamCipher::Ctr(Box::new(new_ctr(&[0; 16], &[0; 16])));
    let p = encode_mirror_packet(
        PacketKind::Video { keyframe: true },
        0x1122_3344_5566_7788,
        &[9; 300],
        &mut c,
    );
    assert_eq!(p.len(), HEADER_LEN + 300);
    assert_eq!(le32(&p), 300);
    assert_eq!((p[4], p[5], p[6], p[7]), (0, 0x10, 0, 0));
    assert_eq!(p[8..16], 0x1122_3344_5566_7788u64.to_le_bytes());
    assert!(p[16..HEADER_LEN].iter().all(|b| *b == 0));
    let p = encode_mirror_packet(PacketKind::Video { keyframe: false }, 1, &[9; 3], &mut c);
    assert_eq!(p[5], 0);
}

#[test]
fn codec_config_and_heartbeat_headers() {
    let mut c = StreamCipher::Ctr(Box::new(new_ctr(&[0; 16], &[0; 16])));
    let avcc = [1u8, 0x64, 0, 0x28, 0xff, 0xe1, 0];
    let p = encode_mirror_packet(
        PacketKind::CodecConfig {
            width: 1280,
            height: 800,
        },
        7,
        &avcc,
        &mut c,
    );
    assert_eq!(le32(&p), 7);
    assert_eq!(p[4..8], [1, 0, 0x16, 0x01]);
    assert_eq!(p[8..16], 7u64.to_le_bytes());
    let f = |o: usize| f32::from_le_bytes(p[o..o + 4].try_into().unwrap());
    for o in [16, 40, 56] {
        assert_eq!(f(o), 1280.0);
        assert_eq!(f(o + 4), 800.0);
    }
    for o in [32, 36, 48, 52] {
        assert_eq!(f(o), 0.0);
    }
    assert_eq!(&p[HEADER_LEN..], &avcc, "codec config is plaintext");
    let h = encode_mirror_packet(PacketKind::Heartbeat, 0, &[], &mut c);
    assert_eq!(h.len(), HEADER_LEN);
    assert_eq!((le32(&h), h[4], h[6]), (0, 2, 0x1e));
}

#[test]
fn ctr_is_one_keystream_across_frames_and_skips_plaintext_packets() {
    let (key, iv) = ([0x31u8; 16], [0x72u8; 16]);
    let frames: [&[u8]; 5] = [
        &[0x01],
        &[0x02, 0x03],
        &[0x04, 0x05, 0x06, 0x07],
        &[0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f, 0x10],
        &[0x11, 0x12, 0x13],
    ];
    let mut c = StreamCipher::Ctr(Box::new(new_ctr(&key, &iv)));
    let mut got = Vec::new();
    for (i, f) in frames.iter().enumerate() {
        got.extend_from_slice(
            &encode_mirror_packet(PacketKind::Video { keyframe: false }, 0, f, &mut c)
                [HEADER_LEN..],
        );
        if i == 1 {
            // Plaintext packets in between must not advance the keystream.
            encode_mirror_packet(PacketKind::Heartbeat, 0, &[], &mut c);
            encode_mirror_packet(
                PacketKind::CodecConfig {
                    width: 2,
                    height: 2,
                },
                0,
                &[1, 2, 3],
                &mut c,
            );
        }
    }
    assert_eq!(got, reference_ctr(key, iv, &frames.concat()));
}

#[test]
fn chacha_seals_with_header_as_aad_and_counts_frames() {
    let key = [7u8; 32];
    let mut c = StreamCipher::ChaCha(ChaChaStream::new(&key));
    let aead = ChaCha20Poly1305::new((&key).into());
    for counter in 0u64..3 {
        let plain = vec![counter as u8; 50];
        let p = encode_mirror_packet(
            PacketKind::Video {
                keyframe: counter == 0,
            },
            99,
            &plain,
            &mut c,
        );
        assert_eq!(le32(&p), 66, "size includes the 16-byte tag");
        let (hdr, body) = p.split_at(HEADER_LEN);
        let (ct, tag) = body.split_at(50);
        let mut nonce = [0u8; 12];
        nonce[4..].copy_from_slice(&counter.to_le_bytes());
        let mut buf = ct.to_vec();
        aead.decrypt_in_place_detached(&nonce.into(), hdr, &mut buf, tag.into())
            .unwrap();
        assert_eq!(buf, plain);
    }
}

#[test]
fn keyframe_detection_and_malformed_avcc() {
    assert_eq!(avcc_is_keyframe(&[0, 0, 0, 2, 0x65, 0x80]), Some(true));
    assert_eq!(
        avcc_is_keyframe(&[0, 0, 0, 1, 0x06, 0, 0, 0, 1, 0x41]),
        Some(false)
    );
    assert_eq!(avcc_is_keyframe(&[0, 0, 0, 9, 0x65]), None);
    assert_eq!(avcc_is_keyframe(&[0, 0]), None);
    assert_eq!(avcc_is_keyframe(&[0xff, 0xff, 0xff, 0xff]), None);
}
