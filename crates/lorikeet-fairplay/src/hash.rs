// SPDX-License-Identifier: GPL-3.0-or-later
//
// Modified MD5 compression and the FairPlay SAP hash. Rust port of doubletake
// internal/airplay/fairplay_md5.go and fairplay_sap.go (LGPL-3.0, conveyed
// under GPL-3.0-or-later per LGPL-3.0 section 2). Those in turn follow the
// open-source playfair / rustplay lineage.
//
// All byte arithmetic wraps, exactly like Go's `byte`. Go operator precedence
// (`<< >> & &^` bind like `*`; `| ^` like `+`) was re-parenthesised for Rust.

#[derive(Clone, Copy)]
pub enum Mutation {
    Swap,
    Cycle,
    Kdf,
}

const SHIFT: [u32; 4 * 4] = [7, 12, 17, 22, 5, 9, 14, 20, 4, 11, 16, 23, 6, 10, 15, 21];

/// RFC 1321 MD5 round constants.
const K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
    0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
    0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
    0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
    0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

/// Standard MD5 rounds, but words are read big-endian and the message schedule
/// is permuted after round 31.
pub fn md5_compress(state: [u32; 4], block: &[u8; 64], mutation: Mutation) -> [u32; 4] {
    let mut msg = [0u32; 16];
    for (i, w) in msg.iter_mut().enumerate() {
        *w = u32::from_be_bytes(block[i * 4..i * 4 + 4].try_into().unwrap());
    }
    let [mut a, mut b, mut c, mut d] = state;
    for round in 0..64 {
        let (f, word) = match round {
            0..=15 => ((b & c) | (!b & d), round),
            16..=31 => ((d & b) | (!d & c), (5 * round + 1) & 15),
            32..=47 => (b ^ c ^ d, (3 * round + 5) & 15),
            _ => (c ^ (b | !d), (7 * round) & 15),
        };
        let rotated = a
            .wrapping_add(f)
            .wrapping_add(K[round])
            .wrapping_add(msg[word])
            .rotate_left(SHIFT[(round / 16) * 4 + round % 4]);
        (a, b, c, d) = (d, b.wrapping_add(rotated), b, c);
        if round == 31 {
            mutate(&mut msg, [a, b, c, d], mutation);
        }
    }
    [
        state[0].wrapping_add(a),
        state[1].wrapping_add(b),
        state[2].wrapping_add(c),
        state[3].wrapping_add(d),
    ]
}

fn mutate(msg: &mut [u32; 16], [a, b, c, d]: [u32; 4], mutation: Mutation) {
    let nib = |x: u32, shift: u32| ((x >> shift) & 15) as usize;
    let indices = [
        nib(a, 0),
        nib(b, 0),
        nib(c, 0),
        nib(d, 0),
        nib(a, 4),
        nib(b, 4),
        nib(c, 4),
        nib(d, 4),
    ];
    match mutation {
        Mutation::Swap => {
            for (i, &j) in indices.iter().enumerate() {
                msg.swap(i, j);
            }
        }
        Mutation::Cycle => {
            let first = msg[indices[0]];
            for i in 0..7 {
                msg[indices[i]] = msg[indices[i + 1]];
            }
            msg[indices[7]] = first;
        }
        Mutation::Kdf => {
            msg.swap(nib(a, 0), nib(b, 0));
            msg.swap(nib(c, 0), nib(d, 0));
            for shift in [4, 8, 12] {
                msg.swap(nib(a, shift), nib(b, shift));
            }
        }
    }
}

pub fn words_le(bytes: &[u8; 16]) -> [u32; 4] {
    std::array::from_fn(|i| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()))
}

pub fn words_to_be(words: [u32; 4]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for (i, w) in words.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
    }
    out
}

const SEED: [u8; 21] = [
    0xed, 0x25, 0xd1, 0xbb, 0xbc, 0x27, 0x9f, 0x02, 0xa2, 0xa9, 0x11, 0x00, 0x0c, 0xb3, 0x52, 0xc0,
    0xbd, 0xe3, 0x1b, 0x49, 0xc7,
];
const INITIAL_HASH: [u8; 20] = [
    0x96, 0x5f, 0xc6, 0x53, 0xf8, 0x46, 0xcc, 0x18, 0xdf, 0xbe, 0xb2, 0xf8, 0x38, 0x62, 0xec, 0x22,
    0x93, 0xd1, 0x20, 0x8f,
];
const INITIAL_MATRIX: [u8; 35] = [
    0x43, 0x54, 0x62, 0x7a, 0x18, 0xc3, 0xd6, 0xb3, 0x9a, 0x56, 0xf6, 0x1c, 0x14, 0x3f, 0x0c, 0x1d,
    0x3b, 0x36, 0x83, 0xb1, 0x39, 0x51, 0x4a, 0xaa, 0x09, 0x3e, 0xfe, 0x44, 0xaf, 0xde, 0xc3, 0x20,
    0x9d, 0x42, 0xb8,
];

fn rot(x: u8, n: u8) -> u8 {
    x.rotate_left(n as u32)
}
fn rotz(x: u8, n: u8) -> u8 {
    if n == 0 {
        0
    } else {
        rot(x, n)
    }
}
fn wide_seed(input: u8, count: u8) -> u8 {
    if count == 0 {
        return SEED[0];
    }
    // Callers mask `count` to 0..=7.
    let i = input as usize;
    SEED[((i << count) | (i >> (8 - count))) % SEED.len()]
}
fn maj(a: u8, b: u8, c: u8) -> u8 {
    a ^ ((a ^ b) & (a ^ c))
}
fn sel(mask: u8, set: u8, clear: u8) -> u8 {
    clear ^ ((set ^ clear) & mask)
}
fn sq(v: u8) -> u8 {
    v.wrapping_mul(v)
}
fn cube(v: u8) -> u8 {
    v.wrapping_mul(v).wrapping_mul(v)
}

/// FairPlay's proprietary (non-standard) SAP hash of one 64-byte block.
pub fn sap_hash(block: &[u8; 64]) -> [u8; 16] {
    let mut hash = INITIAL_HASH;
    let mut matrix = INITIAL_MATRIX;
    let mut aux = [0u8; 10];
    let mut work = [0u8; 210];
    for (i, w) in work.iter_mut().enumerate() {
        *w = block[(i & 63) ^ 3];
    }
    // u32 underflow is intentional: it changes the first of four passes.
    for i in 0u32..840 {
        let at = |k: u32| (i.wrapping_sub(k) % 210) as usize;
        let (x, y, z, w) = (work[at(155)], work[at(57)], work[at(13)], work[at(0)]);
        work[at(0)] = rot(y, 5)
            .wrapping_add(rot(z, 3) ^ w)
            .wrapping_sub(rot(x, 7));
    }

    nonlinear_circuit(&mut hash, &mut matrix, &mut aux, &mut work);

    let mut out = [0u8; 16];
    out[..3].copy_from_slice(&aux[..3]);
    out[4..11].copy_from_slice(&aux[3..]);
    for o in &mut out {
        *o = o.wrapping_add(0xe1);
    }
    out[3] = 0x3d;
    out[11] = 0x3c;
    out[10] ^= aux[3] ^ 133;
    for (i, &v) in work.iter().enumerate() {
        let mut v = v;
        if i < matrix.len() {
            v ^= matrix[i];
        }
        if i < hash.len() {
            v ^= hash[i];
        }
        out[i & 15] ^= v;
    }
    for i in 0usize..256 {
        out[i & 15] ^=
            rot(out[(i + 9) & 15], 1) ^ rot(out[(i + 11) & 15], 6) ^ rot(out[(i + 15) & 15], 5);
    }
    out
}

#[rustfmt::skip]
fn nonlinear_circuit(hash: &mut [u8; 20], matrix: &mut [u8; 35], aux: &mut [u8; 10], work: &mut [u8; 210]) {
    macro_rules! hi { ($i:expr) => { hash[($i as usize) % 20] }; }
    macro_rules! si { ($i:expr) => { SEED[($i as usize) % 21] }; }
    macro_rules! h { ($i:expr) => { hi!(work[$i]) }; }
    macro_rules! m { ($i:expr) => { matrix[(work[$i] as usize) % 35] }; }
    macro_rules! s { ($i:expr) => { si!(work[$i]) }; }
    macro_rules! ma { ($i:expr) => { matrix[(aux[$i] as usize) % 35] }; }

    matrix[12] = 0x14u8.wrapping_add(sel(92, work[64], work[99] / 3) & wide_seed(s!(206), 4));
    work[4] = 2u8.wrapping_mul(sq(work[99] / 5));
    work[153] ^= sq(m!(203)).wrapping_mul(work[190]);
    hash[3] = 0x13 ^ ((s!(205) >> 1) & 0x10);
    work[33] = work[33].wrapping_sub(s!(36) & !9);
    aux[5] = ((m!(67) & !2) | 1 | ((h!(181) >> 6) & 2) | (hash[3] & 0x10)).wrapping_sub(15);
    matrix[12] = 0x07;
    work[2] = work[2].wrapping_sub(64);
    hash[19] = s!(58);
    aux[4] = 92u8.wrapping_sub(m!(32));
    aux[9] = m!(15).wrapping_add(0x9e);
    work[34] = work[34].wrapping_add(si!(aux[9]) / 5);
    hash[19] = hash[19].wrapping_add(0xe6 ^ ((hi!(aux[9]) >> 1) & 0x66));
    work[15] ^= 3u8.wrapping_mul(rotz(work[72], s!(190).wrapping_neg() & 7)).wrapping_sub(9u8.wrapping_mul(s!(126)));
    hash[15] ^= cube(m!(181));
    matrix[4] ^= work[202] / 3;
    matrix[1] = matrix[1].wrapping_add(cube(maj(92u8.wrapping_sub(hi!(aux[4])), !work[105], 0xc6)));
    hash[19] ^= ((224 | (s!(92) & 27)) as u32 * m!(41) as u32 / 3) as u8;
    work[140] = work[140].wrapping_add(rotz(92, work[5].wrapping_neg() & 7));
    matrix[12] = matrix[12].wrapping_add(maj(!work[4] ^ m!(12), work[182], 192));
    work[36] = work[36].wrapping_add(125);
    work[124] = rot(maj(maj(work[138], hash[15], 74), h!(43), 95), 4);
    let aux_hash = hi!(aux[9]);
    aux[1] = 0x4c & !(aux_hash & (s!(68) << 1));
    aux[2] = 222u8.wrapping_sub(maj(
        ((work[177] as u32 + s!(79) as u32) >> 1) as u8,
        (3 * work[148] as u32 / 5) as u8,
        matrix[1],
    ));
    matrix[16] = matrix[16].wrapping_add(((ma!(4) & !0x60) | aux_hash | 8).wrapping_sub(rot(work[33], 2) | 128));
    hash[14] ^= ma!(2);
    work[19] = work[19].wrapping_add(maj(
        rotz(si!(h!(201)), (m!(112) << 1) & 6),
        ((h!(208) & !0x7c) | (h!(164) & 0x7c)) / 5,
        37,
    ));
    matrix[8] = rotz(140, sq(s!(45)).wrapping_neg() & 7) ^ aux[4];
    work[190] = 56;
    work[53] = !((h!(83) | 204) / 5);
    hash[13] = hash[13].wrapping_add(h!(41));
    hash[10] = maj(ma!(4), work[2], aux[2]) / 15;
    aux[3] = 92u8.wrapping_sub(sq(0x28 | (ma!(1) & (0x12 | (s!(2) & 4)))));
    let seed_bits = si!(aux[4]);
    matrix[13] ^= seed_bits;
    aux[6] = 92u8.wrapping_add(sq(maj(m!(179).wrapping_sub(38), aux[2], 177)));
    let expansion_bits = maj(aux[3].wrapping_add(aux[4] & 74), !seed_bits, 121);
    work[47] ^= m!(89).wrapping_add(maj(expansion_bits ^ 0xa6, aux[4], 4));
    aux[7] = (seed_bits / 3)
        .wrapping_sub(ma!(9))
        .wrapping_sub(0x14 | (work[151] & ((aux[4] & 0x88) | 0x62)) | (aux[4] & 0x22));
    let expanded_selector = expansion_bits ^ ((aux[4] & 0xca) >> 1) ^ 75;
    aux[9] = aux[9].wrapping_add(0x80 | (maj(aux[7], work[151], 0x20) & 0x64) | (seed_bits & 0x44) | (ma!(9) & 0x1b));
    matrix[33] ^= work[26];
    matrix[30] = (aux[9] / 3).wrapping_sub((aux[4] & !8) | 0x13) ^ h!(122);
    work[22] = (m!(90) & 0x1b) | 0x44;
    let wide = sel(71, matrix[(expanded_selector as usize) % 35], si!(aux[5])) as u32;
    matrix[18] = matrix[18].wrapping_add(((wide * wide * wide) >> 1) as u8);
    matrix[5] = matrix[5].wrapping_sub(s!(92));
    matrix[18] ^= sel(aux[3], ma!(3), sel(16, m!(183), work[41])).wrapping_mul(sel(expanded_selector, h!(59), work[17]));
    matrix[22] = maj(
        sel(hash[14] | 28, (work[7] & 28) | 0x82, h!(93)),
        rotz(ma!(4), rotz(work[11], m!(28).wrapping_neg() & 7) & 7),
        matrix[33],
    )
    .wrapping_add(74);
    hash[15] = hash[15].wrapping_sub(maj(maj(aux[3], aux[4], 214), si!(h!(39) ^ 217), aux[6]));

    let hash9 = hi!(aux[9]);
    let m57 = m!(57);
    let indexed_hash = hi!((aux[4] / 3).wrapping_sub(aux[9] | work[22])
        ^ aux[6]
        ^ (((m57 | hash9) & (0x52 | (aux[9] & 0x0d))) | (((m57 & hash9) | aux[9]) & 0x20)));
    aux[6] = sq(sq(h!(99))) | ma!(9);
    aux[1] = aux[1].wrapping_add(rotz(h!(151) | s!(202), h!(50) & 7).wrapping_add(maj(
        h!(4),
        ((sel(matrix[16], indexed_hash, m!(138)) as u32 + sel(17, work[33], s!(39)) as u32) / 5) as u8,
        147,
    )));
    aux[0] = sel(hash[10] & 7, ma!(6) & h!(209), sel(0x47, rotz(s!(127), ma!(6) & 7), si!(ma!(5)) << 1));
    let selected_square = sel(198, sq(m!(14)), h!(145) ^ aux[0]);
    let seed9 = si!(aux[9]);
    let hash3 = hi!(aux[3]);
    matrix[2] = matrix[2].wrapping_add(((hash3 << 1) & ((work[25] & 0x96) | (seed9 & 8))) | (seed9 & 0x40));
    matrix[14] = matrix[14].wrapping_sub(sel(34, work[97], ma!(3) & (aux[0] ^ m!(100))));
    work[23] ^= maj(maj(s!(17), hash3, aux[0]), work[50] / 3, 0x76) << 1;
    hash[17] = 115;
    hash[13] = ((maj(hi!(aux[7]), work[10], 82) >> 1) & 0x68) | (h!(39) & 0x17);
    matrix[33] = matrix[33].wrapping_sub(work[113] & 9);
    matrix[28] = matrix[28].wrapping_sub((aux[3] & !0x20) | ((work[110] >> 1) & 0x20));
    work[95] = si!(aux[3]);
    hash[15] = maj(work[95].wrapping_sub(48), !work[184], 189) & cube(maj(aux[7], si!(aux[1]), 0xaa));
    matrix[22] = matrix[22].wrapping_add(work[183]);
    aux[4] ^= 3u8.wrapping_mul(s!(1));
    aux[5] = aux[5].wrapping_add(
        198u8
            .wrapping_mul(maj(s!(178), ma!(1), 209))
            .wrapping_mul(h!(13))
            .wrapping_mul(s!(26) >> 1),
    );
    aux[8] = sel(10, ma!(3), ma!(9));
    matrix[18] = matrix[18].wrapping_sub(sel(hash[15], aux[5] / 15, cube(hi!(aux[6]) | 81)));
    aux[1] = aux[1].wrapping_add((si!(hi!(aux[1])) / 3).wrapping_sub(h!(160)));
    hash[16] = 147u8.wrapping_sub(maj(
        aux[0],
        maj(s!(69), work[172], aux[2].wrapping_sub(selected_square).wrapping_add(77)),
        0xc2 | (aux[0] & 5),
    ));
    hash[3] = hash[3].wrapping_sub(wide_seed(maj(s!(155), work[105], 141), maj(s!(168), h!(29), 6) & 7));
    work[5] = rotz(0x38, (h!(61) / 5).wrapping_neg() & 7) ^ (!ma!(8) / 5);
    work[198] = work[198].wrapping_add(work[3]);
    let wide = (162 | ma!(9)) as u32;
    work[164] = work[164].wrapping_add((wide * wide / 5) as u8);
    aux[2] = maj(rotz(139, aux[5].wrapping_neg() & 6), hi!(aux[3]), 12) | sel(95, cube(seed9), hi!(aux[7]));
    matrix[12] = matrix[12].wrapping_add((16 | ((work[103] | 60) & (aux[2] | (work[103] & 32)))) / 3);
    work[143] = work[143].wrapping_sub(
        0x12 | (sel(aux[9], sel(matrix[8], work[35], aux[7]), aux[8] / 3) & (0x4d | ((work[172] >> 1) & 0x20))),
    );
    matrix[29] = 162;
    hash[15] = hash[15].wrapping_add(maj(m!(149) ^ sq(work[43]), sel(95, h!(125), si!(aux[1])) >> 1, 115));
    aux[9] = aux[9].wrapping_sub(hi!(aux[7]));
    let m17 = m!(17);
    hash[7] = hash[7].wrapping_sub(sq(rotz(ma!(5), m17.wrapping_neg().wrapping_mul(m17 & 1))));
    matrix[8] = matrix[8].wrapping_add(cube(s!(202)).wrapping_sub(work[184]));
    hash[16] = (m!(102) << 1) & 0x84;
    aux[6] ^= si!(aux[7]) >> 1;
    hash[7] = hash[7].wrapping_sub(h!(191).wrapping_sub(sel(177, si!(si!(aux[1])), s!(80) << 1)));
    hash[6] = h!(119);
    hash[12] = (hi!(aux[8]) ^ m!(71).wrapping_add(m!(15))) & maj((work[118] & !0x2c) | 2, sq(hi!(aux[9])), 27);
    let digest_index = sel(0xa9, s!(57).wrapping_mul(231), maj(work[32], ma!(1), 23)) / 5;
    let seed_sample = si!(aux[6]);
    aux[5] = maj(
        (seed_sample & 0x1c) | (h!(82) & 0xa2) | (si!(digest_index) & 0x41),
        maj(cube(hi!(aux[7])), work[82], 92),
        192,
    ) ^ digest_index;
    matrix[25] ^= 2u8
        .wrapping_mul(hi!(aux[9]))
        .wrapping_mul(work[5])
        .wrapping_sub(rotz(aux[4], seed_sample & 7) & aux[3].wrapping_add(110));
}
