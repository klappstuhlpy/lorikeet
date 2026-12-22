//! Receiver side of FairPlay. `playfair_vectors.txt` (m3, ekey, key per line) was produced
//! by the C `playfair_decrypt` that UxPlay uses with real iPhones.
use lorikeet_fairplay::*;

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn keys_match_playfair() {
    let mut n = 0;
    for line in include_str!("playfair_vectors.txt").lines() {
        let v: Vec<Vec<u8>> = line.split(' ').map(unhex).collect();
        let (_, s) = receiver_handshake(&v[0]).unwrap();
        assert_eq!(decrypt_stream_key(&s, &v[1]).unwrap()[..], v[2][..]);
        n += 1;
    }
    assert_eq!(n, 4);
}

#[test]
fn a_sender_completes_the_handshake_and_its_key_arrives() {
    let (mut tx, m1) = fp_setup_phase1();
    let m2 = receiver_setup(&m1).unwrap();
    let m3 = fp_setup_phase2(&mut tx, &m2).unwrap();
    let (m4, rx) = receiver_handshake(&m3).unwrap();
    fp_confirm_m4(&tx, &m3, &m4).unwrap();
    let ekey = encrypt_stream_key(&tx, &[7; 16]).unwrap();
    assert_eq!(decrypt_stream_key(&rx, &ekey).unwrap(), [7; 16]);
}

#[test]
fn hostile_input_is_refused() {
    assert!(receiver_setup(&[0; 4]).is_err());
    assert!(receiver_setup(b"FPLY\x03\x01\x01\x00\x00\x00\x00\x04\x02\x00\x09\xbb").is_err());
    assert!(receiver_handshake(&[0; 164]).is_err());
    assert!(receiver_handshake(&[]).is_err());
}
