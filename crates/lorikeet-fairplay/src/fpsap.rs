// SPDX-License-Identifier: GPL-3.0-or-later
//
// FPSAP key schedule: m3 tail (white-box exchange), session MAC key and the
// AirPlay key-wrapping KDF. Rust port of doubletake internal/airplay/fpsap.go
// and fairplay_crypto.go (LGPL-3.0, conveyed under GPL-3.0-or-later per
// LGPL-3.0 section 2).

use crate::hash::{md5_compress, sap_hash, words_le, words_to_be, Mutation};
use crate::tables::{Network, FIRST_INPUT_MASK, FIRST_TABLES, SECOND_OUTPUT_MASK, SECOND_TABLES};

const INITIAL_SESSION_KEY: [u8; 16] = [
    0xdc, 0xdc, 0xf3, 0xb9, 0x0b, 0x74, 0xdc, 0xfb, 0x86, 0x7f, 0xf7, 0x60, 0x16, 0x72, 0x90, 0x51,
];
const KDF_PREFIX: [u8; 17] = [
    0xfa, 0x9c, 0xad, 0x4d, 0x4b, 0x68, 0x26, 0x8c, 0x7f, 0xf3, 0x88, 0x99, 0xde, 0x92, 0x2e, 0x95,
    0x1e,
];
const KDF_SUFFIX: [u8; 17] = [
    0xec, 0x4e, 0x27, 0x5e, 0xfd, 0xf2, 0xe8, 0x30, 0x97, 0xae, 0x70, 0xfb, 0xe0, 0x00, 0x3f, 0x1c,
    0x39,
];
const DESCRIPTOR_PREFIX: [u8; 17] = [
    0xa0, 0x44, 0x9c, 0x4d, 0x09, 0xe4, 0xbd, 0x7f, 0x6e, 0xc5, 0xd0, 0xcc, 0x35, 0x9d, 0xa7, 0x46,
    0x7a,
];
const DESCRIPTOR_SUFFIX: [u8; 17] = [
    0x97, 0xb5, 0x0f, 0x84, 0xe2, 0x15, 0x5a, 0x9c, 0x24, 0x99, 0x1c, 0xf4, 0x3a, 0x09, 0x63, 0x55,
    0x47,
];
const FIXED_BLOCK: [u8; 16] = [
    0xaf, 0xc2, 0x2b, 0xa0, 0x49, 0xef, 0xfc, 0xfb, 0xfe, 0x67, 0xac, 0x5e, 0xbe, 0xf6, 0xfb, 0xcb,
];
const FIRST_POSITIONS: [usize; 16] = [0, 5, 10, 15, 4, 9, 14, 3, 8, 13, 2, 7, 12, 1, 6, 11];
const SECOND_POSITIONS: [usize; 16] = [0, 13, 10, 7, 4, 1, 14, 11, 8, 5, 2, 15, 12, 9, 6, 3];

/// 17-byte prefix || a || b || 17-byte suffix, MD5-padded to five blocks.
fn padded_record(prefix: &[u8; 17], a: &[u8; 128], b: &[u8; 128], suffix: &[u8; 17]) -> [u8; 320] {
    let mut out = [0u8; 320];
    out[..17].copy_from_slice(prefix);
    out[17..145].copy_from_slice(a);
    out[145..273].copy_from_slice(b);
    out[273..290].copy_from_slice(suffix);
    out[290] = 0x80;
    out[312..].copy_from_slice(&(290u64 * 8).to_le_bytes());
    out
}

fn blocks(data: &[u8; 320]) -> impl Iterator<Item = &[u8; 64]> {
    data.as_chunks::<64>().0.iter()
}

fn add_le(state: &mut [u32; 4], bytes: &[u8; 16]) {
    for (s, w) in state.iter_mut().zip(words_le(bytes)) {
        *s = s.wrapping_add(w);
    }
}

/// AES-128 key that wraps the stream key, from receiver SAP and m3 sender SAP.
pub fn wrapping_key(receiver_sap: &[u8; 128], sender_sap: &[u8; 128]) -> [u8; 16] {
    let material = padded_record(&KDF_PREFIX, sender_sap, receiver_sap, &KDF_SUFFIX);
    let mut state = words_le(&INITIAL_SESSION_KEY);
    for block in blocks(&material) {
        state = md5_compress(state, block, Mutation::Kdf);
        add_le(&mut state, &sap_hash(block));
    }
    words_to_be(state)
}

/// Session descriptor: seeds the white-box exchange and is the ekey HMAC key.
pub fn descriptor(m3_sap: &[u8; 128], m2_sap: &[u8; 128]) -> [u8; 20] {
    let padded = padded_record(&DESCRIPTOR_PREFIX, m3_sap, m2_sap, &DESCRIPTOR_SUFFIX);
    let mut state = words_le(&INITIAL_SESSION_KEY);
    let mut first_final = [0u32; 4];
    for (i, block) in blocks(&padded).enumerate() {
        add_le(&mut state, &sap_hash(block));
        state = md5_compress(state, block, Mutation::Cycle);
        if i == 4 {
            first_final = state;
            state = md5_compress(state, block, Mutation::Cycle);
        }
    }
    let mut out = [0u8; 20];
    out[..4].copy_from_slice(&first_final[0].to_be_bytes());
    out[4..].copy_from_slice(&words_to_be(state));
    out
}

fn masks(seed: &[u8; 20]) -> [[u8; 16]; 9] {
    const STATE: [u32; 4] = [0x1d4a4587, 0x92f39fcc, 0x1d87d836, 0xcdc86697];
    const SUFFIX: [u8; 15] = [
        0x57, 0xd8, 0xee, 0xcb, 0xde, 0xfb, 0xcf, 0x59, 0x1c, 0x27, 0xa2, 0xcf, 0xbe, 0xb0, 0x89,
    ];
    std::array::from_fn(|i| {
        let mut block = [0u8; 64];
        block[..20].copy_from_slice(seed);
        block[20] = i as u8;
        block[21..36].copy_from_slice(&SUFFIX);
        block[36] = 0x80;
        block[56..60].copy_from_slice(&0x320u32.to_le_bytes());
        words_to_be(md5_compress(STATE, &block, Mutation::Swap))
    })
}

fn digest32(left: &[u8; 16], right: &[u8; 16]) -> [u8; 16] {
    const STATE: [u32; 4] = [0xb9f3dcdc, 0xfbdc740b, 0x60f77f86, 0x51907216];
    let mut block = [0u8; 64];
    block[..16].copy_from_slice(left);
    block[16..32].copy_from_slice(right);
    block[32] = 0x80;
    block[56..60].copy_from_slice(&0x100u32.to_le_bytes());
    words_to_be(md5_compress(STATE, &block, Mutation::Swap))
}

fn mix(tables: &Network, state: &mut [u8; 16], substituted: &[u8; 16]) {
    for word in 0..4 {
        for out in 0..4 {
            state[word * 4 + out] = (0..4).fold(0, |acc, inp| {
                acc ^ tables.mix_columns[inp][out].mix(substituted[word * 4 + inp])
            });
        }
    }
}

fn first_network(masks: &[[u8; 16]; 9]) -> [u8; 16] {
    let mut state = FIXED_BLOCK;
    state
        .iter_mut()
        .zip(FIRST_INPUT_MASK)
        .for_each(|(s, m)| *s ^= m);
    for (bank, mask) in masks.iter().enumerate() {
        let mut sub = [0u8; 16];
        for (out, &inp) in FIRST_POSITIONS.iter().enumerate() {
            sub[out] = FIRST_TABLES.round_substitution[bank][inp].substitute(state[inp]);
        }
        mix(&FIRST_TABLES, &mut state, &sub);
        state.iter_mut().zip(mask).for_each(|(s, m)| *s ^= m);
    }
    std::array::from_fn(|out| {
        let inp = FIRST_POSITIONS[out];
        FIRST_TABLES.final_substitution[inp].substitute(state[inp])
    })
}

fn second_network(mut state: [u8; 16], masks: &[[u8; 16]; 9]) -> [u8; 16] {
    for bank in (0..9).rev() {
        let mut sub = [0u8; 16];
        for (out, &inp) in SECOND_POSITIONS.iter().enumerate() {
            sub[out] = SECOND_TABLES.round_substitution[bank][out].substitute(state[inp])
                ^ masks[bank][out];
        }
        mix(&SECOND_TABLES, &mut state, &sub);
    }
    std::array::from_fn(|out| {
        SECOND_TABLES.final_substitution[out].substitute(state[SECOND_POSITIONS[out]])
            ^ SECOND_OUTPUT_MASK[out]
    })
}

/// 20-byte m3 tail for the given sender (m3) and receiver (m2) SAPs.
pub fn exchange(m3_sap: &[u8; 128], m2_sap: &[u8; 128]) -> [u8; 20] {
    let masks = masks(&descriptor(m3_sap, m2_sap));
    let left = digest32(&first_network(&masks), &FIXED_BLOCK);
    let whitebox = second_network(left, &masks);
    let mut out = [0u8; 20];
    out[..4].copy_from_slice(&whitebox[..4]);
    out[4..].copy_from_slice(&digest32(&left, &whitebox));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    /// doubletake TestFPSAPTableData: checksum of the fully expanded tables,
    /// guarding the mechanical Go-to-Rust table conversion.
    #[test]
    fn table_checksum() {
        let mut h = Sha256::new();
        let mut written = FIRST_INPUT_MASK.len();
        h.update(FIRST_INPUT_MASK);
        for t in [&FIRST_TABLES, &SECOND_TABLES] {
            let mut write = |d: &[u8]| {
                written += d.len();
                h.update(d);
            };
            for l in t.round_substitution.iter().flatten() {
                write(&std::array::from_fn::<u8, 256, _>(|v| {
                    l.substitute(v as u8)
                }));
            }
            for row in &t.mix_columns {
                write(&std::array::from_fn::<u8, 1024, _>(|i| {
                    row[i % 4].mix((i / 4) as u8)
                }));
            }
            for l in &t.final_substitution {
                write(&std::array::from_fn::<u8, 256, _>(|v| {
                    l.substitute(v as u8)
                }));
            }
        }
        assert_eq!(written, 90128);
        let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "28d0986abebe30458348dfa2957aa1d52d6f3ad5a9468c5d8a9c4139b7ca2b43"
        );
    }
}
