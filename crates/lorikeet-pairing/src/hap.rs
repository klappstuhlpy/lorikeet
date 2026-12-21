//! HAP (HomeKit Accessory Protocol) pairing as AirPlay 2 receivers speak it.
//!
//! Ported from research/rustplay/crates/core/src/crypto/hap.rs (`PairClient`) and
//! research/rustplay/crates/tx/src/pairing.rs, cross-checked against
//! research/doubletake/internal/airplay/pairing.go (tvOS 17+ behaviour).
//!
//! Wire format: every message is a TLV8 body POSTed with `Content-Type: application/octet-stream`
//! to `/pair-setup` or `/pair-verify` on the control connection. `/pair-pin-start` (empty body)
//! makes the Apple TV show its 4-digit PIN; some receivers answer it with RTSP 453, which the
//! transport must treat as success.
//!
//! Headers are the transport's job (not part of [`Transport::post`]):
//! `X-Apple-HKP: 5` (screen-capture pairing; what doubletake uses for PIN pairing on modern
//! Apple receivers, see [`HKP_SCREEN_CAPTURE`]), `4` for transient, `3` for legacy receivers;
//! `X-Apple-Client-Name`, `X-Apple-Client-ID: <controller_id>`; on `/pair-verify` also
//! `X-Apple-PD: 1`.
//!
//! PIN pair-setup (M1..M6), SRP-6a over the RFC 5054 3072-bit group (g = 5), SHA-512,
//! user "Pair-Setup", password = PIN:
//!   M1 -> {Method 0, State 1}
//!   M2 <- {State 2, Salt, PublicKey B}
//!   M3 -> {State 3, PublicKey A (padded to 384 bytes), Proof M1}
//!   M4 <- {State 4, Proof M2}          (wrong PIN: {State 4, Error 2})
//!   M5 -> {EncryptedData, State 5}     ChaCha20-Poly1305, key HKDF(K, "Pair-Setup-Encrypt-Salt",
//!         "Pair-Setup-Encrypt-Info"), nonce "PS-Msg05"; inner TLV {Identifier, PublicKey (Ed25519
//!         LTPK), Signature over HKDF(K, "Pair-Setup-Controller-Sign-*") | id | LTPK, ACL 0x12}
//!   M6 <- {State 6, EncryptedData}     nonce "PS-Msg06"; inner {Identifier, PublicKey, Signature
//!         over HKDF(K, "Pair-Setup-Accessory-Sign-*") | id | LTPK}
//! Transient pair-setup: M1 adds Flags 0x10, password "3939", stops after M4; control keys come
//! from the 64-byte SRP key K.
//!
//! Pair-verify (X25519 + Ed25519):
//!   M1 -> {State 1, PublicKey (X25519)}
//!   M2 <- {State 2, PublicKey, EncryptedData}  key HKDF(shared, "Pair-Verify-Encrypt-Salt",
//!         "Pair-Verify-Encrypt-Info"), nonce "PV-Msg02"; inner {Identifier, Signature over
//!         server_pk | id | client_pk}
//!   M3 -> {State 3, EncryptedData}  nonce "PV-Msg03"; inner {Identifier, Signature over
//!         client_pk | controller_id | server_pk}
//!   M4 <- {State 4}                 (unknown controller: {State 4, Error 2})
//! Control channel keys: HKDF-SHA512(secret, "Control-Salt", "Control-Write-Encryption-Key" /
//! "Control-Read-Encryption-Key"), named from the sender's side.
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::ChaCha20Poly1305;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use hkdf::Hkdf;
use lorikeet_wire::{tlv8_decode, tlv8_encode};
use num_bigint::BigUint;
use rand::RngCore;
use sha2::{Digest, Sha512};
use srp::client::SrpClient;
use srp::types::SrpGroup;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

use crate::{Credentials, PairError, SessionKeys, Transport};

const OCTETS: &str = "application/octet-stream";

/// `X-Apple-HKP` values the transport sends with pairing requests.
pub const HKP_LEGACY: u8 = 3;
pub const HKP_TRANSIENT: u8 = 4;
pub const HKP_SCREEN_CAPTURE: u8 = 5;

/// OPACK `{"com.apple.ScreenCapture": true}`; current receivers reject an HKP 5 pairing whose
/// M5 lacks it (doubletake pairing.go `screenCaptureACL`).
pub const SCREEN_CAPTURE_ACL: &[u8] = b"\xe1\x57com.apple.ScreenCapture\x01";

const T_METHOD: u8 = 0x00;
const T_ID: u8 = 0x01;
const T_SALT: u8 = 0x02;
const T_PUBKEY: u8 = 0x03;
const T_PROOF: u8 = 0x04;
const T_ENCRYPTED: u8 = 0x05;
const T_STATE: u8 = 0x06;
const T_ERROR: u8 = 0x07;
const T_RETRY_DELAY: u8 = 0x08;
const T_SIGNATURE: u8 = 0x0a;
const T_ACL: u8 = 0x12;
const T_FLAGS: u8 = 0x13;
const FLAG_TRANSIENT: u32 = 0x10;
const ERR_AUTH: u8 = 2;
const ERR_BACKOFF: u8 = 3;

type Tlv = Vec<(u8, Vec<u8>)>;

pub struct SrpClientProof {
    /// A, left-padded to the modulus width.
    pub a_pub: Vec<u8>,
    /// K = H(S).
    pub key: Zeroizing<Vec<u8>>,
    pub m1: Vec<u8>,
    /// Expected server proof H(A | M1 | K).
    pub m2: Vec<u8>,
}

fn pad(v: &[u8], width: usize) -> Vec<u8> {
    let mut out = vec![0u8; width.saturating_sub(v.len())];
    out.extend_from_slice(v);
    out
}

/// SRP-6a client step in the HAP flavour. The `srp` crate's own `process_reply` is not usable:
/// it hashes unpadded A|B for u and uses M1 = H(A|B|S); HAP needs u = H(PAD(A)|PAD(B)),
/// K = H(S) and M1 = H(H(N) xor H(g) | H(I) | s | A | B | K) with natural (unpadded) A and B
/// (rustplay srp.rs, doubletake completeSRPProof). x, k, A and S come from the crate.
#[doc(hidden)]
pub fn srp_client<D: Digest>(
    n: &[u8],
    g: &[u8],
    user: &[u8],
    password: &[u8],
    salt: &[u8],
    a: &[u8],
    b_pub: &[u8],
) -> Result<SrpClientProof, PairError> {
    let group = SrpGroup {
        n: BigUint::from_bytes_be(n),
        g: BigUint::from_bytes_be(g),
    };
    let width = group.n.to_bytes_be().len();
    let b = BigUint::from_bytes_be(b_pub);
    if b_pub.len() > width || &b % &group.n == BigUint::default() {
        return Err(PairError::Protocol("invalid SRP public key B"));
    }
    let client = SrpClient::<D>::new(&group);
    // ponytail: BigUint intermediates (a, x, S) are not zeroized; num-bigint has no zeroize support.
    let a = BigUint::from_bytes_be(a);
    let a_pub = client.compute_a_pub(&a);
    let (a_nat, b_nat) = (a_pub.to_bytes_be(), b.to_bytes_be());
    let u = BigUint::from_bytes_be(
        &D::new()
            .chain_update(pad(&a_nat, width))
            .chain_update(pad(&b_nat, width))
            .finalize(),
    );
    if u == BigUint::default() {
        return Err(PairError::Protocol("invalid SRP parameter u"));
    }
    let k = srp::utils::compute_k::<D>(&group);
    let x = SrpClient::<D>::compute_x(
        SrpClient::<D>::compute_identity_hash(user, password).as_slice(),
        salt,
    );
    let s = Zeroizing::new(
        client
            .compute_premaster_secret(&b, &k, &x, &a, &u)
            .to_bytes_be(),
    );
    let key = Zeroizing::new(D::digest(&*s).to_vec());
    let hn = D::digest(group.n.to_bytes_be());
    let hg = D::digest(group.g.to_bytes_be());
    let hxor: Vec<u8> = hn.iter().zip(hg.iter()).map(|(x, y)| x ^ y).collect();
    let m1 = D::new()
        .chain_update(&hxor)
        .chain_update(D::digest(user))
        .chain_update(salt)
        .chain_update(&a_nat)
        .chain_update(&b_nat)
        .chain_update(&*key)
        .finalize()
        .to_vec();
    let m2 = D::new()
        .chain_update(&a_nat)
        .chain_update(&m1)
        .chain_update(&*key)
        .finalize()
        .to_vec();
    Ok(SrpClientProof {
        a_pub: pad(&a_nat, width),
        key,
        m1,
        m2,
    })
}

fn hkdf32(secret: &[u8], salt: &str, info: &str) -> Zeroizing<[u8; 32]> {
    let mut out = Zeroizing::new([0u8; 32]);
    // 32 bytes is always a valid HKDF-SHA512 output length.
    let _ = Hkdf::<Sha512>::new(Some(salt.as_bytes()), secret).expand(info.as_bytes(), &mut *out);
    out
}

/// (write, read) keys for the encrypted control channel, from the sender's point of view.
pub fn control_keys(secret: &[u8]) -> ([u8; 32], [u8; 32]) {
    (
        *hkdf32(secret, "Control-Salt", "Control-Write-Encryption-Key"),
        *hkdf32(secret, "Control-Salt", "Control-Read-Encryption-Key"),
    )
}

fn session_keys(shared: [u8; 32], secret: &[u8]) -> SessionKeys {
    let (control_write, control_read) = control_keys(secret);
    SessionKeys {
        shared,
        control_write,
        control_read,
        secret: secret.to_vec(),
    }
}

fn nonce(label: &[u8; 8]) -> chacha20poly1305::Nonce {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(label);
    n.into()
}

fn seal(key: &[u8; 32], label: &[u8; 8], plain: &[u8]) -> Result<Vec<u8>, PairError> {
    ChaCha20Poly1305::new(key.into())
        .encrypt(&nonce(label), plain)
        .map_err(|_| PairError::Protocol("encryption failed"))
}

fn open(key: &[u8; 32], label: &[u8; 8], ct: &[u8]) -> Result<Zeroizing<Vec<u8>>, PairError> {
    ChaCha20Poly1305::new(key.into())
        .decrypt(&nonce(label), ct)
        .map(Zeroizing::new)
        .map_err(|_| PairError::Unauthenticated("encrypted data did not decrypt"))
}

fn find(items: &Tlv, tag: u8) -> Option<&[u8]> {
    items
        .iter()
        .find(|(t, _)| *t == tag)
        .map(|(_, v)| v.as_slice())
}

fn field<'a>(items: &'a Tlv, tag: u8, what: &'static str) -> Result<&'a [u8], PairError> {
    find(items, tag).ok_or(PairError::Protocol(what))
}

fn key32(v: &[u8], what: &'static str) -> Result<[u8; 32], PairError> {
    v.try_into().map_err(|_| PairError::Protocol(what))
}

fn decode(body: &[u8]) -> Result<Tlv, PairError> {
    tlv8_decode(body).map_err(|_| PairError::Protocol("truncated TLV8"))
}

/// Decodes a receiver reply, mapping HAP error TLVs and checking the expected state.
fn reply(body: &[u8], state: u8, auth_error: PairError) -> Result<Tlv, PairError> {
    let items = decode(body)?;
    if let Some(code) = find(&items, T_ERROR) {
        return Err(match code.first().copied().unwrap_or(1) {
            ERR_AUTH => auth_error,
            ERR_BACKOFF => {
                let delay = find(&items, T_RETRY_DELAY).unwrap_or(&[]);
                let retry_after_secs = delay
                    .iter()
                    .take(8)
                    .rev()
                    .fold(0u64, |acc, b| acc << 8 | u64::from(*b));
                PairError::Backoff { retry_after_secs }
            }
            c => PairError::Rejected(c),
        });
    }
    match find(&items, T_STATE) {
        Some([s]) if *s == state => Ok(items),
        _ => Err(PairError::Protocol("unexpected pairing state")),
    }
}

fn verify_sig(ltpk: &[u8; 32], msg: &[u8], sig: &[u8]) -> Result<(), PairError> {
    let sig: [u8; 64] = sig
        .try_into()
        .map_err(|_| PairError::Protocol("signature length"))?;
    VerifyingKey::from_bytes(ltpk)
        .map_err(|_| PairError::Unauthenticated("invalid receiver Ed25519 key"))?
        .verify(msg, &Signature::from_bytes(&sig))
        .map_err(|_| PairError::Unauthenticated("receiver signature mismatch"))
}

fn random32() -> Zeroizing<[u8; 32]> {
    let mut b = Zeroizing::new([0u8; 32]);
    rand::rngs::OsRng.fill_bytes(&mut *b);
    b
}

/// Asks the receiver to display its PIN. Call before prompting the user.
pub async fn pair_pin_start<T: Transport>(t: &mut T) -> Result<(), PairError> {
    t.post("/pair-pin-start", OCTETS, Vec::new())
        .await
        .map(drop)
}

/// M1..M4 shared by PIN and transient setup; returns the SRP session key K.
async fn srp_exchange<T: Transport>(
    t: &mut T,
    password: &str,
    transient: bool,
) -> Result<Zeroizing<Vec<u8>>, PairError> {
    let mut m1 = vec![(T_METHOD, vec![0]), (T_STATE, vec![1])];
    if transient {
        m1.push((T_FLAGS, FLAG_TRANSIENT.to_le_bytes().to_vec()));
    }
    let m2 = reply(
        &t.post("/pair-setup", OCTETS, tlv8_encode(&m1)).await?,
        2,
        PairError::BadPin,
    )?;
    let salt = field(&m2, T_SALT, "M2 salt")?;
    let b_pub = field(&m2, T_PUBKEY, "M2 public key")?;
    let n = srp::groups::G_3072.n.to_bytes_be();
    let srp = srp_client::<Sha512>(
        &n,
        &[5],
        b"Pair-Setup",
        password.as_bytes(),
        salt,
        &*random32(),
        b_pub,
    )?;
    let m3 = tlv8_encode(&[
        (T_STATE, vec![3]),
        (T_PUBKEY, srp.a_pub.clone()),
        (T_PROOF, srp.m1.clone()),
    ]);
    let m4 = reply(
        &t.post("/pair-setup", OCTETS, m3).await?,
        4,
        PairError::BadPin,
    )?;
    if field(&m4, T_PROOF, "M4 proof")? != srp.m2.as_slice() {
        return Err(PairError::Unauthenticated("receiver SRP proof mismatch"));
    }
    Ok(srp.key)
}

/// Full PIN pair-setup with the receiver the user chose (`expected_receiver_id`, e.g. the mDNS
/// deviceid). The returned `receiver_id` is that id, never the one the device reports, so a LAN
/// device cannot pick which stored entry it lands in. Save only after a successful
/// [`pair_verify`]. On any error nothing is returned, so nothing can be stored; the caller
/// may simply retry (a new SRP exchange starts from M1).
pub async fn pair_setup_pin<T: Transport>(
    t: &mut T,
    pin: &str,
    controller_id: &str,
    expected_receiver_id: &str,
) -> Result<Credentials, PairError> {
    if !valid_id(expected_receiver_id.as_bytes()) || !valid_id(controller_id.as_bytes()) {
        return Err(PairError::Protocol("empty or control-character identifier"));
    }
    if pin.is_empty() {
        return Err(PairError::BadPin);
    }
    let key = srp_exchange(t, pin, false).await?;
    let enc = hkdf32(&key, "Pair-Setup-Encrypt-Salt", "Pair-Setup-Encrypt-Info");
    let ltsk = SigningKey::from_bytes(&random32());
    let ltpk = ltsk.verifying_key().to_bytes();
    let sign_x = hkdf32(
        &key,
        "Pair-Setup-Controller-Sign-Salt",
        "Pair-Setup-Controller-Sign-Info",
    );
    let id = controller_id.as_bytes();
    let sig = ltsk.sign(&[&sign_x[..], id, &ltpk].concat()).to_bytes();
    let sub = Zeroizing::new(tlv8_encode(&[
        (T_ID, id.to_vec()),
        (T_PUBKEY, ltpk.to_vec()),
        (T_SIGNATURE, sig.to_vec()),
        (T_ACL, SCREEN_CAPTURE_ACL.to_vec()),
    ]));
    let m5 = tlv8_encode(&[
        (T_ENCRYPTED, seal(&enc, b"PS-Msg05", &sub)?),
        (T_STATE, vec![5]),
    ]);
    let m6 = reply(
        &t.post("/pair-setup", OCTETS, m5).await?,
        6,
        PairError::BadPin,
    )?;
    let plain = open(
        &enc,
        b"PS-Msg06",
        field(&m6, T_ENCRYPTED, "M6 encrypted data")?,
    )?;
    let sub = decode(&plain)?;
    let rid = field(&sub, T_ID, "M6 identifier")?;
    if !valid_id(rid) {
        return Err(PairError::Protocol(
            "M6 identifier empty or has control characters",
        ));
    }
    let peer_ltpk = key32(
        field(&sub, T_PUBKEY, "M6 public key")?,
        "M6 public key length",
    )?;
    let acc_x = hkdf32(
        &key,
        "Pair-Setup-Accessory-Sign-Salt",
        "Pair-Setup-Accessory-Sign-Info",
    );
    verify_sig(
        &peer_ltpk,
        &[&acc_x[..], rid, &peer_ltpk].concat(),
        field(&sub, T_SIGNATURE, "M6 signature")?,
    )?;
    let accessory_id = String::from_utf8(rid.to_vec())
        .map_err(|_| PairError::Protocol("M6 identifier not UTF-8"))?;
    Ok(Credentials {
        receiver_id: expected_receiver_id.to_owned(),
        accessory_id,
        controller_id: controller_id.to_owned(),
        ltsk: ltsk.to_bytes(),
        ltpk,
        peer_ltpk,
    })
}

/// Transient pair-setup (PIN "3939", nothing stored). The receiver is not authenticated.
pub async fn pair_setup_transient<T: Transport>(t: &mut T) -> Result<SessionKeys, PairError> {
    let key = srp_exchange(t, "3939", true).await?;
    let shared = key32(&key[..32], "SRP key length")?;
    Ok(session_keys(shared, &key))
}

/// Pair-verify with stored credentials; yields the keys for the encrypted control channel.
pub async fn pair_verify<T: Transport>(
    t: &mut T,
    c: &Credentials,
) -> Result<SessionKeys, PairError> {
    let secret = StaticSecret::from(*random32());
    let client_pk = PublicKey::from(&secret).to_bytes();
    let m1 = tlv8_encode(&[(T_STATE, vec![1]), (T_PUBKEY, client_pk.to_vec())]);
    let m2 = reply(
        &t.post("/pair-verify", OCTETS, m1).await?,
        2,
        PairError::NotPaired,
    )?;
    let server_pk = key32(
        field(&m2, T_PUBKEY, "verify M2 public key")?,
        "verify M2 public key length",
    )?;
    let shared = secret.diffie_hellman(&PublicKey::from(server_pk));
    if !shared.was_contributory() {
        return Err(PairError::Unauthenticated("low-order X25519 key"));
    }
    let shared = Zeroizing::new(shared.to_bytes());
    let key = hkdf32(
        &*shared,
        "Pair-Verify-Encrypt-Salt",
        "Pair-Verify-Encrypt-Info",
    );
    let sub = decode(&open(
        &key,
        b"PV-Msg02",
        field(&m2, T_ENCRYPTED, "verify M2 encrypted data")?,
    )?)?;
    let rid = field(&sub, T_ID, "verify M2 identifier")?;
    if rid != c.accessory_id.as_bytes() {
        return Err(PairError::IdMismatch);
    }
    verify_sig(
        &c.peer_ltpk,
        &[&server_pk[..], rid, &client_pk].concat(),
        field(&sub, T_SIGNATURE, "verify M2 signature")?,
    )?;
    let id = c.controller_id.as_bytes();
    let sig = SigningKey::from_bytes(&c.ltsk)
        .sign(&[&client_pk[..], id, &server_pk].concat())
        .to_bytes();
    let inner = tlv8_encode(&[(T_ID, id.to_vec()), (T_SIGNATURE, sig.to_vec())]);
    let m3 = tlv8_encode(&[
        (T_STATE, vec![3]),
        (T_ENCRYPTED, seal(&key, b"PV-Msg03", &inner)?),
    ]);
    // An empty or state-less M4 is not a confirmation (doubletake hapPairVerify).
    reply(
        &t.post("/pair-verify", OCTETS, m3).await?,
        4,
        PairError::NotPaired,
    )?;
    Ok(session_keys(*shared, &*shared))
}

/// Identifiers must be non-empty UTF-8 without control characters (they are store keys and
/// end up in the line-based keyring record).
pub(crate) fn valid_id(id: &[u8]) -> bool {
    std::str::from_utf8(id).is_ok_and(|s| !s.is_empty() && !s.chars().any(char::is_control))
}
