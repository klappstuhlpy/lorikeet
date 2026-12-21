//! (b) wrong PIN, (d) full setup + verify, (e) malformed receiver replies; transient pairing.
mod common;

use std::cell::RefCell;
use std::collections::HashMap;

use common::{hkdf, FakeReceiver, ACCESSORY_ID, DEVICE_ID};
use lorikeet_pairing::{
    may_replace, pair_pin_start, pair_setup_pin, pair_setup_transient, pair_verify,
    CredentialStore, Credentials, PairError, SCREEN_CAPTURE_ACL,
};
use lorikeet_wire::{tlv8_decode, tlv8_encode};

const CONTROLLER: &str = "8F2B1C3D-0000-4000-8000-0123456789AB";

#[derive(Default)]
struct MemStore(RefCell<HashMap<String, Credentials>>);
impl CredentialStore for MemStore {
    fn load(&self, id: &str) -> Option<Credentials> {
        self.0.borrow().get(id).cloned()
    }
    fn save(&self, c: &Credentials) {
        if may_replace(self.load(&c.receiver_id).as_ref(), c) {
            self.0.borrow_mut().insert(c.receiver_id.clone(), c.clone());
        }
    }
    fn forget(&self, id: &str) {
        self.0.borrow_mut().remove(id);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn wrong_pin_is_bad_pin_saves_nothing_and_retry_works() {
    let mut rx = FakeReceiver::new("4827");
    let store = MemStore::default();
    pair_pin_start(&mut rx).await.unwrap();
    let err = pair_setup_pin(&mut rx, "0000", CONTROLLER, DEVICE_ID)
        .await
        .unwrap_err();
    assert!(matches!(err, PairError::BadPin), "{err:?}");
    // M5 must not have been sent after the rejected proof.
    assert_eq!(rx.posts, ["/pair-pin-start", "/pair-setup", "/pair-setup"]);
    assert!(rx.controller.is_none());
    if let Ok(c) = pair_setup_pin(&mut rx, "", CONTROLLER, DEVICE_ID).await {
        store.save(&c);
    }
    assert!(
        store.load(DEVICE_ID).is_none(),
        "nothing stored after a failed pairing"
    );
    // Retry with the correct PIN on the same receiver works.
    let c = pair_setup_pin(&mut rx, "4827", CONTROLLER, DEVICE_ID)
        .await
        .unwrap();
    store.save(&c);
    assert!(store.load(DEVICE_ID).is_some());
}

#[tokio::test(flavor = "current_thread")]
async fn pin_setup_then_verify_derives_equal_session_keys() {
    let mut rx = FakeReceiver::new("4827");
    let c = pair_setup_pin(&mut rx, "4827", CONTROLLER, DEVICE_ID)
        .await
        .unwrap();
    assert_eq!(c.receiver_id, DEVICE_ID);
    assert_eq!(c.accessory_id, ACCESSORY_ID);
    assert_eq!(c.controller_id, CONTROLLER);
    assert_eq!(c.peer_ltpk, rx.ltsk.verifying_key().to_bytes());
    let (id, ltpk) = rx.controller.clone().unwrap();
    assert_eq!((id.as_slice(), ltpk), (CONTROLLER.as_bytes(), c.ltpk));
    assert_eq!(rx.acl.as_deref(), Some(SCREEN_CAPTURE_ACL));

    let keys = pair_verify(&mut rx, &c).await.unwrap();
    let shared = rx.verify_shared.unwrap();
    assert_eq!(keys.shared, shared);
    assert_eq!(keys.secret.as_slice(), shared.as_slice());
    assert_eq!(
        keys.control_write,
        hkdf(&shared, "Control-Salt", "Control-Write-Encryption-Key")
    );
    assert_eq!(
        keys.control_read,
        hkdf(&shared, "Control-Salt", "Control-Read-Encryption-Key")
    );
    assert_ne!(keys.control_write, keys.control_read);
}

#[tokio::test(flavor = "current_thread")]
async fn verify_rejects_unknown_controller_and_wrong_receiver_key() {
    let mut rx = FakeReceiver::new("4827");
    let mut c = pair_setup_pin(&mut rx, "4827", CONTROLLER, DEVICE_ID)
        .await
        .unwrap();
    // Receiver forgot us (error 2 at M4) -> NotPaired.
    let mut other = FakeReceiver::new("4827");
    assert!(matches!(
        pair_verify(&mut other, &c).await,
        Err(PairError::NotPaired)
    ));
    // A different receiver key must not verify.
    c.peer_ltpk = ed25519_dalek::SigningKey::from_bytes(&[1; 32])
        .verifying_key()
        .to_bytes();
    assert!(pair_verify(&mut rx, &c).await.is_err());
}

#[tokio::test(flavor = "current_thread")]
async fn transient_setup_uses_3939_and_srp_key() {
    let mut rx = FakeReceiver::new("unused");
    let keys = pair_setup_transient(&mut rx).await.unwrap();
    let k = rx.setup_key.clone().unwrap();
    assert_eq!(k.len(), 64);
    assert_eq!(keys.secret.as_slice(), k.as_slice());
    assert_eq!(keys.shared[..], k[..32]);
    assert_eq!(
        keys.control_write,
        hkdf(&k, "Control-Salt", "Control-Write-Encryption-Key")
    );
    assert!(rx.controller.is_none(), "transient stops after M4");
}

fn without(body: Vec<u8>, tag: u8) -> Vec<u8> {
    let items: Vec<_> = tlv8_decode(&body)
        .unwrap()
        .into_iter()
        .filter(|(t, _)| *t != tag)
        .collect();
    tlv8_encode(&items)
}

fn with_state(body: Vec<u8>, state: u8) -> Vec<u8> {
    let items: Vec<_> = tlv8_decode(&body)
        .unwrap()
        .into_iter()
        .map(|(t, v)| if t == 6 { (t, vec![state]) } else { (t, v) })
        .collect();
    tlv8_encode(&items)
}

type Mangle = fn(Vec<u8>) -> Vec<u8>;

fn mangles() -> Vec<(&'static str, Mangle)> {
    vec![
        ("empty", |_| Vec::new()),
        ("truncated", |mut b| {
            b.pop();
            b
        }),
        ("cut in half", |b| b[..b.len() / 2].to_vec()),
        ("wrong state", |b| with_state(b, 9)),
        ("no state", |b| without(b, 6)),
        ("no public key", |b| without(b, 3)),
        ("no salt", |b| without(b, 2)),
        ("no proof", |b| without(b, 4)),
        ("no encrypted data", |b| without(b, 5)),
        ("garbage", |_| vec![0xff; 7]),
        ("flipped last byte", |mut b| {
            if let Some(x) = b.last_mut() {
                *x ^= 1;
            }
            b
        }),
        ("error 1", |_| tlv8_encode(&[(6, vec![2]), (7, vec![1])])),
        ("empty error", |_| tlv8_encode(&[(6, vec![2]), (7, vec![])])),
        ("backoff", |_| {
            tlv8_encode(&[(6, vec![2]), (7, vec![3]), (8, vec![5, 0])])
        }),
    ]
}

#[tokio::test(flavor = "current_thread")]
async fn malformed_replies_return_err_never_panic() {
    let mut checked = 0;
    for target in [2u8, 4, 6] {
        for (name, m) in mangles() {
            let mut rx = FakeReceiver::new("4827");
            rx.tamper = Some(Box::new(move |s, b| if s == target { m(b) } else { b }));
            let r = pair_setup_pin(&mut rx, "4827", CONTROLLER, DEVICE_ID).await;
            // A mangle that removes a field the step does not use may still succeed; anything
            // else must be an error. "no salt"/"no proof" at M6 and similar are no-ops.
            let untouched = matches!(
                (target, name),
                (2, "no proof" | "no encrypted data")
                    | (4, "no salt" | "no public key" | "no encrypted data")
                    | (6, "no salt" | "no public key" | "no proof")
            );
            assert_eq!(r.is_ok(), untouched, "pair-setup M{target} {name}: {r:?}");
            checked += 1;
        }
    }

    for target in [2u8, 4] {
        for (name, m) in mangles() {
            let mut rx = FakeReceiver::new("4827");
            let c = pair_setup_pin(&mut rx, "4827", CONTROLLER, DEVICE_ID)
                .await
                .unwrap();
            rx.tamper = Some(Box::new(move |s, b| if s == target { m(b) } else { b }));
            let r = pair_verify(&mut rx, &c).await;
            let untouched = matches!(
                (target, name),
                (2, "no salt" | "no proof")
                    | (
                        4,
                        "no salt" | "no public key" | "no proof" | "no encrypted data"
                    )
            );
            assert_eq!(r.is_ok(), untouched, "pair-verify M{target} {name}: {r:?}");
            checked += 1;
        }
    }
    assert_eq!(checked, 14 * 5);
}

#[tokio::test(flavor = "current_thread")]
async fn backoff_reports_retry_delay() {
    let mut rx = FakeReceiver::new("4827");
    rx.tamper = Some(Box::new(|s, b| {
        if s == 2 {
            tlv8_encode(&[(6, vec![2]), (7, vec![3]), (8, vec![30])])
        } else {
            b
        }
    }));
    let r = pair_setup_pin(&mut rx, "4827", CONTROLLER, DEVICE_ID).await;
    assert!(
        matches!(
            r,
            Err(PairError::Backoff {
                retry_after_secs: 30
            })
        ),
        "{r:?}"
    );
}

/// Pairs and verifies, storing only after verify succeeds (the intended caller flow).
async fn pair_and_store(rx: &mut FakeReceiver, store: &MemStore) -> Result<(), PairError> {
    let c = pair_setup_pin(rx, "4827", CONTROLLER, DEVICE_ID).await?;
    pair_verify(rx, &c).await?;
    store.save(&c);
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn store_key_is_the_chosen_id_not_the_claimed_one() {
    // A rogue device claims some other receiver's identity in M6; it is still filed under the
    // id the user picked, so it cannot land in another receiver's entry.
    let mut rx = FakeReceiver::new("4827");
    rx.m6_id = b"AA:BB:CC:DD:EE:FF".to_vec();
    rx.verify_id = rx.m6_id.clone();
    let c = pair_setup_pin(&mut rx, "4827", CONTROLLER, DEVICE_ID)
        .await
        .unwrap();
    assert_eq!(
        (c.receiver_id.as_str(), c.accessory_id.as_str()),
        (DEVICE_ID, "AA:BB:CC:DD:EE:FF")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn verify_id_differing_from_m6_id_is_id_mismatch_and_nothing_stored() {
    let store = MemStore::default();
    let mut rx = FakeReceiver::new("4827");
    rx.verify_id = b"SOMEONE-ELSE".to_vec();
    assert_eq!(
        pair_and_store(&mut rx, &store).await,
        Err(PairError::IdMismatch)
    );
    assert!(store.load(DEVICE_ID).is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn overwrite_with_different_receiver_key_is_refused_until_forget() {
    let store = MemStore::default();
    pair_and_store(&mut FakeReceiver::new("4827"), &store)
        .await
        .unwrap();
    let original = store.load(DEVICE_ID).unwrap().peer_ltpk;
    // Same receiver re-paired: allowed (controller key changes, receiver key does not).
    pair_and_store(&mut FakeReceiver::new("4827"), &store)
        .await
        .unwrap();
    // A different device answering for the same id: refused.
    let mut rogue = FakeReceiver::new("4827");
    rogue.ltsk = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    pair_and_store(&mut rogue, &store).await.unwrap();
    assert_eq!(store.load(DEVICE_ID).unwrap().peer_ltpk, original);
    // After an explicit forget the new device can be stored.
    store.forget(DEVICE_ID);
    pair_and_store(&mut rogue, &store).await.unwrap();
    assert_eq!(
        store.load(DEVICE_ID).unwrap().peer_ltpk,
        rogue.ltsk.verifying_key().to_bytes()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn empty_or_control_character_ids_are_rejected() {
    for bad in [&b""[..], b"evil\nv2", b"tab\tid", b"\x00", b"\xff\xfe"] {
        let mut rx = FakeReceiver::new("4827");
        rx.m6_id = bad.to_vec();
        let r = pair_setup_pin(&mut rx, "4827", CONTROLLER, DEVICE_ID).await;
        assert!(
            matches!(r, Err(PairError::Protocol(_))),
            "M6 id {bad:?}: {r:?}"
        );
    }
    for (controller, expected) in [
        ("", DEVICE_ID),
        (CONTROLLER, ""),
        (CONTROLLER, "a\nb"),
        ("x\u{7f}", DEVICE_ID),
    ] {
        let mut rx = FakeReceiver::new("4827");
        let r = pair_setup_pin(&mut rx, "4827", controller, expected).await;
        assert!(
            matches!(r, Err(PairError::Protocol(_))),
            "{controller:?}/{expected:?}: {r:?}"
        );
        assert!(rx.posts.is_empty(), "rejected before touching the receiver");
    }
}
