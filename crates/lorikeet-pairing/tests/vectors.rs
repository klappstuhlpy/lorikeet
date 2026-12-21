//! (a) SRP-6a and HKDF outputs against golden vectors from the reference sources.
use lorikeet_pairing::{control_keys, srp_client, SCREEN_CAPTURE_ACL};
use sha1::Sha1;
use sha2::Digest;

fn vector(name: &str) -> Vec<u8> {
    let line = include_str!("fixtures/vectors.txt")
        .lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix('='))
        .unwrap_or_else(|| panic!("vector {name} missing"));
    (0..line.len() / 2)
        .map(|i| u8::from_str_radix(&line[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

#[test]
fn srp_matches_rfc5054_appendix_b() {
    let out = srp_client::<Sha1>(
        &vector("rfc5054_n"),
        &[2],
        b"alice",
        b"password123",
        &vector("rfc5054_salt"),
        &vector("rfc5054_a"),
        &vector("rfc5054_B"),
    )
    .unwrap();
    assert_eq!(out.a_pub, vector("rfc5054_A"));
    assert_eq!(
        out.key.as_slice(),
        Sha1::digest(vector("rfc5054_S")).as_slice()
    );
    assert_eq!(out.m1.len(), 20);
    assert_eq!(out.m2.len(), 20);
}

#[test]
fn srp_rejects_degenerate_server_key() {
    let n = vector("rfc5054_n");
    for b in [vec![0u8; 128], n.clone(), vec![]] {
        assert!(srp_client::<Sha1>(&n, &[2], b"alice", b"p", &[1], &[3; 32], &b).is_err());
    }
}

#[test]
fn control_keys_match_known_answers() {
    let (write, read) = control_keys(&vector("control_secret"));
    assert_eq!(write.to_vec(), vector("control_write"));
    assert_eq!(read.to_vec(), vector("control_read"));
}

#[test]
fn screen_capture_acl_matches_reference() {
    assert_eq!(SCREEN_CAPTURE_ACL, vector("screen_capture_acl").as_slice());
}
