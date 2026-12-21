//! Scripted fake Apple TV for pair-setup / pair-verify. Its SRP side is written here with
//! num-bigint directly (server equations B = kv + g^b, S = (A v^u)^b), so it checks the
//! client's math independently instead of reusing it.
#![allow(dead_code)]

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::ChaCha20Poly1305;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use hkdf::Hkdf;
use lorikeet_pairing::{PairError, Transport};
use lorikeet_wire::{tlv8_decode, tlv8_encode};
use num_bigint::BigUint;
use sha2::{Digest, Sha512};
use x25519_dalek::{PublicKey, StaticSecret};

/// mDNS deviceid the user picked (store key).
pub const DEVICE_ID: &str = "C8:D0:83:00:11:22";
/// HAP accessory identifier the fake proves in M6/V2 (Apple TV may use its `pi` UUID).
pub const ACCESSORY_ID: &str = "6E1A2B3C-4D5E-4F60-8172-93A4B5C6D7E8";
const N_HEX: &str = "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7EDEE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF0598DA48361C55D39A69163FA8FD24CF5F83655D23DCA3AD961C62F356208552BB9ED529077096966D670C354E4ABC9804F1746C08CA18217C32905E462E36CE3BE39E772C180E86039B2783A2EC07A28FB5C55DF06F4C52C9DE2BCBF6955817183995497CEA956AE515D2261898FA051015728E5A8AAAC42DAD33170D04507A33A85521ABDF1CBA64ECFB850458DBEF0A8AEA71575D060C7DB3970F85A6E1E4C7ABF5AE8CDB0933D71E8C94E04A25619DCEE3D2261AD2EE6BF12FFA06D98A0864D87602733EC86A64521F2B18177B200CBBE117577A615D6C770988C0BAD946E208E24FA074E5AB3143DB5BFCE0FD108E4B82D120A93AD2CAFFFFFFFFFFFFFFFF";

type Tamper = Box<dyn FnMut(u8, Vec<u8>) -> Vec<u8>>;

pub struct FakeReceiver {
    pin: String,
    pub ltsk: SigningKey,
    pub tamper: Option<Tamper>,
    /// Identifier sent in M6 and in pair-verify M2 (a rogue device can claim anything).
    pub m6_id: Vec<u8>,
    pub verify_id: Vec<u8>,
    pub posts: Vec<String>,
    salt: [u8; 16],
    b: BigUint,
    password: String,
    transient: bool,
    pub setup_key: Option<Vec<u8>>,
    pub controller: Option<(Vec<u8>, [u8; 32])>,
    pub acl: Option<Vec<u8>>,
    verify: Option<([u8; 32], [u8; 32], [u8; 32])>, // (server pub, client pub, shared)
    pub verify_shared: Option<[u8; 32]>,
}

pub fn hkdf(secret: &[u8], salt: &str, info: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    Hkdf::<Sha512>::new(Some(salt.as_bytes()), secret)
        .expand(info.as_bytes(), &mut out)
        .unwrap();
    out
}

fn nonce(label: &[u8; 8]) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(label);
    n
}

fn seal(key: &[u8; 32], label: &[u8; 8], plain: &[u8]) -> Vec<u8> {
    ChaCha20Poly1305::new(key.into())
        .encrypt(&nonce(label).into(), plain)
        .unwrap()
}

fn open(key: &[u8; 32], label: &[u8; 8], ct: &[u8]) -> Vec<u8> {
    ChaCha20Poly1305::new(key.into())
        .decrypt(&nonce(label).into(), ct)
        .unwrap()
}

fn find(items: &[(u8, Vec<u8>)], tag: u8) -> Option<&[u8]> {
    items
        .iter()
        .find(|(t, _)| *t == tag)
        .map(|(_, v)| v.as_slice())
}

fn h(parts: &[&[u8]]) -> Vec<u8> {
    let mut d = Sha512::new();
    for p in parts {
        d.update(p);
    }
    d.finalize().to_vec()
}

fn pad(v: &BigUint) -> Vec<u8> {
    let b = v.to_bytes_be();
    let mut out = vec![0u8; 384 - b.len()];
    out.extend(b);
    out
}

fn group() -> (BigUint, BigUint) {
    (
        BigUint::parse_bytes(N_HEX.as_bytes(), 16).unwrap(),
        BigUint::from(5u8),
    )
}

impl FakeReceiver {
    pub fn new(pin: &str) -> Self {
        Self {
            pin: pin.into(),
            ltsk: SigningKey::from_bytes(&[0x42; 32]),
            tamper: None,
            m6_id: ACCESSORY_ID.into(),
            verify_id: ACCESSORY_ID.into(),
            posts: Vec::new(),
            salt: [0x5a; 16],
            b: BigUint::from_bytes_be(&[0x77; 32]),
            password: String::new(),
            transient: false,
            setup_key: None,
            controller: None,
            acl: None,
            verify: None,
            verify_shared: None,
        }
    }

    fn srp(&self) -> (BigUint, BigUint, BigUint, BigUint, BigUint) {
        let (n, g) = group();
        let k = BigUint::from_bytes_be(&h(&[&n.to_bytes_be(), &pad(&g)]));
        let inner = h(&[b"Pair-Setup:", self.password.as_bytes()]);
        let x = BigUint::from_bytes_be(&h(&[&self.salt, &inner]));
        let v = g.modpow(&x, &n);
        let b_pub = (&k * &v + g.modpow(&self.b, &n)) % &n;
        (n, g, k, v, b_pub)
    }

    fn setup(&mut self, body: &[u8]) -> (u8, Vec<u8>) {
        let items = tlv8_decode(body).unwrap();
        match find(&items, 6).unwrap() {
            [1] => {
                assert_eq!(find(&items, 0), Some(&[0u8][..]), "M1 method");
                self.transient = find(&items, 0x13).is_some_and(|f| f.first() == Some(&0x10));
                self.password = if self.transient {
                    "3939".into()
                } else {
                    self.pin.clone()
                };
                let (.., b_pub) = self.srp();
                (
                    2,
                    tlv8_encode(&[(6, vec![2]), (2, self.salt.to_vec()), (3, pad(&b_pub))]),
                )
            }
            [3] => {
                let (n, g, _, v, b_pub) = self.srp();
                let a_padded = find(&items, 3).unwrap();
                assert_eq!(a_padded.len(), 384, "A must be padded to 384 bytes");
                let a_pub = BigUint::from_bytes_be(a_padded);
                let u = BigUint::from_bytes_be(&h(&[&pad(&a_pub), &pad(&b_pub)]));
                let s = ((&a_pub * v.modpow(&u, &n)) % &n).modpow(&self.b, &n);
                let key = h(&[&s.to_bytes_be()]);
                let hxor: Vec<u8> = h(&[&n.to_bytes_be()])
                    .iter()
                    .zip(h(&[&g.to_bytes_be()]))
                    .map(|(a, b)| a ^ b)
                    .collect();
                let (a_nat, b_nat) = (a_pub.to_bytes_be(), b_pub.to_bytes_be());
                let m1 = h(&[
                    &hxor,
                    &h(&[b"Pair-Setup"]),
                    &self.salt,
                    &a_nat,
                    &b_nat,
                    &key,
                ]);
                if find(&items, 4) != Some(&m1[..]) {
                    return (4, tlv8_encode(&[(6, vec![4]), (7, vec![2])]));
                }
                let m2 = h(&[&a_nat, &m1, &key]);
                self.setup_key = Some(key);
                (4, tlv8_encode(&[(6, vec![4]), (4, m2)]))
            }
            [5] => {
                let key = self.setup_key.clone().unwrap();
                let enc_key = hkdf(&key, "Pair-Setup-Encrypt-Salt", "Pair-Setup-Encrypt-Info");
                let sub =
                    tlv8_decode(&open(&enc_key, b"PS-Msg05", find(&items, 5).unwrap())).unwrap();
                let id = find(&sub, 1).unwrap().to_vec();
                let ltpk: [u8; 32] = find(&sub, 3).unwrap().try_into().unwrap();
                let sig: [u8; 64] = find(&sub, 0x0a).unwrap().try_into().unwrap();
                let x = hkdf(
                    &key,
                    "Pair-Setup-Controller-Sign-Salt",
                    "Pair-Setup-Controller-Sign-Info",
                );
                VerifyingKey::from_bytes(&ltpk)
                    .unwrap()
                    .verify(&[&x[..], &id, &ltpk].concat(), &Signature::from_bytes(&sig))
                    .expect("controller M5 signature");
                self.acl = find(&sub, 0x12).map(<[u8]>::to_vec);
                self.controller = Some((id, ltpk));
                let ax = hkdf(
                    &key,
                    "Pair-Setup-Accessory-Sign-Salt",
                    "Pair-Setup-Accessory-Sign-Info",
                );
                let our = self.ltsk.verifying_key().to_bytes();
                let rid = self.m6_id.as_slice();
                let sig = self.ltsk.sign(&[&ax[..], rid, &our].concat()).to_bytes();
                let sub =
                    tlv8_encode(&[(1, rid.to_vec()), (3, our.to_vec()), (0x0a, sig.to_vec())]);
                (
                    6,
                    tlv8_encode(&[(6, vec![6]), (5, seal(&enc_key, b"PS-Msg06", &sub))]),
                )
            }
            other => panic!("unexpected pair-setup state {other:?}"),
        }
    }

    fn verify(&mut self, body: &[u8]) -> (u8, Vec<u8>) {
        let items = tlv8_decode(body).unwrap();
        match find(&items, 6).unwrap() {
            [1] => {
                let client: [u8; 32] = find(&items, 3).unwrap().try_into().unwrap();
                let secret = StaticSecret::from([0x33u8; 32]);
                let server = PublicKey::from(&secret).to_bytes();
                let shared = secret.diffie_hellman(&PublicKey::from(client)).to_bytes();
                let key = hkdf(
                    &shared,
                    "Pair-Verify-Encrypt-Salt",
                    "Pair-Verify-Encrypt-Info",
                );
                let rid = self.verify_id.as_slice();
                let sig = self
                    .ltsk
                    .sign(&[&server[..], rid, &client].concat())
                    .to_bytes();
                let sub = tlv8_encode(&[(1, rid.to_vec()), (0x0a, sig.to_vec())]);
                self.verify = Some((server, client, shared));
                (
                    2,
                    tlv8_encode(&[
                        (6, vec![2]),
                        (3, server.to_vec()),
                        (5, seal(&key, b"PV-Msg02", &sub)),
                    ]),
                )
            }
            [3] => {
                let (server, client, shared) = self.verify.take().unwrap();
                let key = hkdf(
                    &shared,
                    "Pair-Verify-Encrypt-Salt",
                    "Pair-Verify-Encrypt-Info",
                );
                let sub = tlv8_decode(&open(&key, b"PV-Msg03", find(&items, 5).unwrap())).unwrap();
                let id = find(&sub, 1).unwrap();
                let sig: [u8; 64] = find(&sub, 0x0a).unwrap().try_into().unwrap();
                let ok = self.controller.as_ref().is_some_and(|(cid, ltpk)| {
                    cid == id
                        && VerifyingKey::from_bytes(ltpk)
                            .unwrap()
                            .verify(
                                &[&client[..], id, &server].concat(),
                                &Signature::from_bytes(&sig),
                            )
                            .is_ok()
                });
                if !ok {
                    return (4, tlv8_encode(&[(6, vec![4]), (7, vec![2])]));
                }
                self.verify_shared = Some(shared);
                (4, tlv8_encode(&[(6, vec![4])]))
            }
            other => panic!("unexpected pair-verify state {other:?}"),
        }
    }
}

impl Transport for FakeReceiver {
    async fn post(
        &mut self,
        path: &str,
        content_type: &str,
        body: Vec<u8>,
    ) -> Result<Vec<u8>, PairError> {
        if path != "/pair-pin-start" {
            assert_eq!(content_type, "application/octet-stream");
        }
        self.posts.push(path.to_owned());
        let (state, reply) = match path {
            "/pair-setup" => self.setup(&body),
            "/pair-verify" => self.verify(&body),
            "/pair-pin-start" => return Ok(Vec::new()),
            other => panic!("unexpected path {other}"),
        };
        Ok(match self.tamper.as_mut() {
            Some(t) => t(state, reply),
            None => reply,
        })
    }
}
