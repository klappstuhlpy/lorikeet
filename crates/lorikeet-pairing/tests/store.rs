//! (c) credential store round trips.
use std::cell::RefCell;
use std::collections::HashMap;

use lorikeet_pairing::{
    decode_credentials, encode_credentials, may_replace, CredentialStore, Credentials, KeyringStore,
};

fn creds() -> Credentials {
    Credentials {
        receiver_id: "C8:D0:83:00:11:22".into(),
        accessory_id: "6E1A2B3C-4D5E-4F60-8172-93A4B5C6D7E8".into(),
        controller_id: "8F2B1C3D-0000-4000-8000-0123456789AB".into(),
        ltsk: [1; 32],
        ltpk: [2; 32],
        peer_ltpk: [3; 32],
    }
}

fn same(a: &Credentials, b: &Credentials) -> bool {
    (a.receiver_id == b.receiver_id)
        & (a.accessory_id == b.accessory_id)
        & (a.controller_id == b.controller_id)
        & (a.ltsk == b.ltsk)
        & (a.ltpk == b.ltpk)
        & (a.peer_ltpk == b.peer_ltpk)
}

#[derive(Default)]
struct MemStore(RefCell<HashMap<String, String>>);
// Stores the same encoded form KeyringStore writes, so the encoding is exercised too.
impl CredentialStore for MemStore {
    fn load(&self, id: &str) -> Option<Credentials> {
        decode_credentials(self.0.borrow().get(id)?)
    }
    fn save(&self, c: &Credentials) {
        self.0
            .borrow_mut()
            .insert(c.receiver_id.clone(), encode_credentials(c));
    }
    fn forget(&self, id: &str) {
        self.0.borrow_mut().remove(id);
    }
}

#[test]
fn in_memory_store_round_trips() {
    let s = MemStore::default();
    assert!(s.load("C8:D0:83:00:11:22").is_none());
    s.save(&creds());
    assert!(same(&s.load("C8:D0:83:00:11:22").unwrap(), &creds()));
    assert!(s.load("other").is_none());
}

#[test]
fn decode_rejects_malformed_without_panicking() {
    let good = encode_credentials(&creds());
    for bad in [
        String::new(),
        "v1".into(),
        good.replace("v2", "v1"),
        good.replacen("C8:D0", "C8\tD0", 1),
        good.replacen("C8:D0:83:00:11:22", "", 1),
        good[..good.len() - 1].into(),
        format!("{good}\nextra"),
        good.replace('0', "z"),
        "v2\n\n\n\n\n\n".into(),
        "\u{0}\u{ffff}".into(),
    ] {
        assert!(decode_credentials(&bad).is_none(), "{bad:?}");
    }
}

#[test]
fn debug_does_not_print_key_bytes() {
    let mut c = creds();
    c.ltsk = [0xab; 32];
    let s = format!("{c:?}");
    assert!(s.contains("C8:D0:83:00:11:22"));
    assert!(
        !s.contains("ab") && !s.contains("171") && !s.contains("[1"),
        "{s}"
    );
}

/// Touches the real Windows Credential Manager; run with `cargo test -- --ignored`.
#[test]
#[ignore]
fn keyring_store_round_trips() {
    let mut c = creds();
    c.receiver_id = "lorikeet-test-receiver".into();
    KeyringStore.save(&c);
    assert!(same(&KeyringStore.load(&c.receiver_id).unwrap(), &c));
    // A different receiver key must not overwrite the entry.
    let mut rogue = c.clone();
    rogue.peer_ltpk = [9; 32];
    KeyringStore.save(&rogue);
    assert_eq!(
        KeyringStore.load(&c.receiver_id).unwrap().peer_ltpk,
        c.peer_ltpk
    );
    KeyringStore.forget(&c.receiver_id);
    assert!(KeyringStore.load(&c.receiver_id).is_none());
}

#[test]
fn may_replace_only_same_receiver_key() {
    let old = creds();
    let mut same_rx = creds();
    same_rx.ltsk = [7; 32];
    same_rx.ltpk = [8; 32];
    let mut other_rx = creds();
    other_rx.peer_ltpk = [9; 32];
    assert!(may_replace(None, &other_rx));
    assert!(may_replace(Some(&old), &same_rx));
    assert!(!may_replace(Some(&old), &other_rx));
}
