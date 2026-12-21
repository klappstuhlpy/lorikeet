use lorikeet_wire::*;

fn rng(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

#[test]
fn random_bytes_never_panic() {
    let mut s = 0x9E3779B97F4A7C15u64;
    let seeds: [&[u8]; 3] = [
        b"RTSP/1.0 200 OK\r\nContent-Length: 4\r\n\r\nabcd",
        b"HTTP/1.1 200 OK\r\nA: b\r\n\r\n",
        b"",
    ];
    for i in 0..20000 {
        let mut v: Vec<u8> = seeds[i % 3].to_vec();
        for _ in 0..(rng(&mut s) % 40) {
            let r = rng(&mut s);
            if v.is_empty() || r.is_multiple_of(3) {
                v.push(r as u8)
            } else {
                let n = v.len();
                v[(r >> 8) as usize % n] = (r >> 24) as u8
            }
        }
        let _ = decode_response(&v);
        let _ = tlv8_decode(&v);
        let _ = plist_from_bytes(&v);
    }
}

fn seed_plist() -> Vec<u8> {
    use plist::Value as V;
    let d = V::Dictionary(
        [
            (
                "a".to_string(),
                V::Array(vec![
                    V::Integer(1.into()),
                    V::String("x".into()),
                    V::Data(vec![7; 300]),
                ]),
            ),
            (
                "b".to_string(),
                V::Dictionary([("c".to_string(), V::Boolean(true))].into_iter().collect()),
            ),
        ]
        .into_iter()
        .collect(),
    );
    plist_to_bytes(&d).unwrap()
}

#[test]
fn plist_trailer_and_body_mutations() {
    let seed = seed_plist();
    assert!(plist_from_bytes(&seed).is_ok());
    let mut s = 0x1234_5678_9ABC_DEF1u64;
    let t0 = std::time::Instant::now();
    for _ in 0..5000 {
        let mut v = seed.clone();
        let n = v.len();
        for _ in 0..(1 + rng(&mut s) % 4) {
            let r = rng(&mut s);
            // 2/3 of mutations hit the 32-byte trailer, the rest the body
            let i = if !r.is_multiple_of(3) {
                n - 32 + (r >> 8) as usize % 32
            } else {
                (r >> 8) as usize % n
            };
            v[i] = if r.is_multiple_of(5) {
                0xFF
            } else {
                (r >> 24) as u8
            };
        }
        let c = std::time::Instant::now();
        let _ = plist_from_bytes(&v);
        assert!(c.elapsed().as_secs() < 2, "slow plist case");
    }
    assert!(t0.elapsed().as_secs() < 8);
}

#[test]
fn plist_lying_object_count_rejected() {
    let mut v = seed_plist();
    let n = v.len();
    v[n - 24..n - 16].copy_from_slice(&u64::MAX.to_be_bytes());
    assert!(plist_from_bytes(&v).is_err());
}

#[test]
fn plist_xml_rejected() {
    assert!(
        plist_from_bytes(b"<?xml version=\"1.0\"?><plist version=\"1.0\"><dict/></plist>").is_err()
    );
}

#[test]
fn plist_deep_nesting_rejected_without_crash() {
    // object i (0..n) is an array holding object i+1; last is an empty array. 1-byte refs.
    let n = 100_000usize;
    // refs/offsets need >1 byte: use 4-byte refs and 4-byte offsets.
    let mut b = b"bplist00".to_vec();
    let mut offs = Vec::with_capacity(n);
    for i in 0..n {
        offs.push(b.len() as u32);
        if i + 1 < n {
            b.push(0xA1);
            b.extend((i as u32 + 1).to_be_bytes());
        } else {
            b.push(0xA0);
        }
    }
    let table = b.len() as u64;
    for o in offs {
        b.extend(o.to_be_bytes());
    }
    b.extend([0u8; 6]);
    b.extend([4, 4]);
    b.extend((n as u64).to_be_bytes());
    b.extend(0u64.to_be_bytes());
    b.extend(table.to_be_bytes());
    let h = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(move || plist_from_bytes(&b).is_err())
        .unwrap();
    assert!(h.join().unwrap());
}

#[test]
fn tlv8_seed_mutations() {
    let seeds = [
        tlv8_encode(&[(6, vec![1])]),
        tlv8_encode(&[(3, vec![5; 600])]),
        tlv8_encode(&[(1, vec![1, 2]), (2, vec![9; 40]), (6, vec![2])]),
        tlv8_encode(&[(7, vec![])]),
    ];
    let mut s = 0xDEAD_BEEF_CAFE_F00Du64;
    for i in 0..20000 {
        let mut v = seeds[i % 4].clone();
        for _ in 0..(1 + rng(&mut s) % 3) {
            let r = rng(&mut s);
            let n = v.len();
            let idx = if r.is_multiple_of(2) {
                1.min(n - 1)
            } else {
                (r >> 8) as usize % n
            };
            v[idx] = (r >> 24) as u8;
        }
        let _ = tlv8_decode(&v);
    }
}

/// Hand-built bplist: 1-byte refs, 2-byte offsets. Each object is raw bytes; top = last unless given.
fn bplist(objs: &[Vec<u8>], top: u64) -> Vec<u8> {
    let mut b = b"bplist00".to_vec();
    let mut offs = vec![];
    for o in objs {
        offs.push(b.len() as u16);
        b.extend(o);
    }
    let tab = b.len() as u64;
    for o in offs {
        b.extend(o.to_be_bytes());
    }
    b.extend([0u8; 6]);
    b.extend([2, 1]);
    b.extend((objs.len() as u64).to_be_bytes());
    b.extend(top.to_be_bytes());
    b.extend(tab.to_be_bytes());
    b
}

#[test]
fn plist_shared_pair_expansion_rejected_fast() {
    let mut objs = vec![vec![0xA0]];
    for i in 1..=20u8 {
        objs.push(vec![0xA2, i - 1, i - 1]);
    }
    let b = bplist(&objs, 20);
    assert!(b.len() < 1024);
    let t = std::time::Instant::now();
    assert!(plist_from_bytes(&b).is_err());
    assert!(t.elapsed().as_millis() < 1000);
    // 40 levels as well
    let mut objs = vec![vec![0xA0]];
    for i in 1..=40u8 {
        objs.push(vec![0xA2, i - 1, i - 1]);
    }
    assert!(plist_from_bytes(&bplist(&objs, 40)).is_err());
}

#[test]
fn plist_small_sharing_ok_cycle_and_range_rejected() {
    // top array of 2 refs to the same empty array: 3 expanded nodes, accepted
    assert!(plist_from_bytes(&bplist(&[vec![0xA0], vec![0xA2, 0, 0]], 1)).is_ok());
    // self-reference
    assert!(plist_from_bytes(&bplist(&[vec![0xA1, 0]], 0)).is_err());
    // two-object cycle
    assert!(plist_from_bytes(&bplist(&[vec![0xA1, 1], vec![0xA1, 0]], 0)).is_err());
    // ref out of range, top out of range
    assert!(plist_from_bytes(&bplist(&[vec![0xA1, 9]], 0)).is_err());
    assert!(plist_from_bytes(&bplist(&[vec![0xA0]], 5)).is_err());
}
