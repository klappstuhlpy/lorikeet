use lorikeet_wire::*;

#[test]
fn fragmented_roundtrip() {
    let big: Vec<u8> = (0..600u32).map(|i| i as u8).collect();
    let items = vec![(3u8, big.clone()), (6, vec![1])];
    let enc = tlv8_encode(&items);
    assert_eq!(enc.len(), 600 + 3 * 2 + 3);
    assert_eq!(tlv8_decode(&enc).unwrap(), items);
}

#[test]
fn exact_255_and_empty() {
    let items = vec![(1u8, vec![9u8; 255]), (2, vec![])];
    assert_eq!(tlv8_decode(&tlv8_encode(&items)).unwrap(), items);
}

#[test]
fn truncated_rejected() {
    assert_eq!(tlv8_decode(&[1]), Err(WireError::TruncatedTlv));
    assert_eq!(tlv8_decode(&[1, 5, 0, 0]), Err(WireError::TruncatedTlv));
}
