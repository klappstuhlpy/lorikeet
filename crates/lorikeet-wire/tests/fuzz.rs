use lorikeet_wire::*;

fn rng(s: &mut u64) -> u64 { *s ^= *s << 13; *s ^= *s >> 7; *s ^= *s << 17; *s }

#[test]
fn random_bytes_never_panic() {
    let mut s = 0x9E3779B97F4A7C15u64;
    let seeds: [&[u8]; 3] = [b"RTSP/1.0 200 OK\r\nContent-Length: 4\r\n\r\nabcd", b"HTTP/1.1 200 OK\r\nA: b\r\n\r\n", b""];
    for i in 0..20000 {
        let mut v: Vec<u8> = seeds[i % 3].to_vec();
        for _ in 0..(rng(&mut s) % 40) {
            let r = rng(&mut s);
            if v.is_empty() || r % 3 == 0 { v.push(r as u8) } else { let n = v.len(); v[(r >> 8) as usize % n] = (r >> 24) as u8 }
        }
        let _ = decode_response(&v);
        let _ = tlv8_decode(&v);
        let _ = plist_from_bytes(&v);
    }
}
