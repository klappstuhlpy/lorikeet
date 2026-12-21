//! Credential persistence in the Windows Credential Manager (via `keyring`), one generic
//! credential per receiver: service "lorikeet", user = receiver id.
use zeroize::Zeroizing;

use crate::{CredentialStore, Credentials};

const SERVICE: &str = "lorikeet";
const VERSION: &str = "v1";

pub struct KeyringStore;

impl KeyringStore {
    /// Forgets a receiver (e.g. after it reported `NotPaired`). Missing entries are fine.
    pub fn delete(&self, id: &str) {
        if let Ok(e) = keyring::Entry::new(SERVICE, id) {
            let _ = e.delete_credential();
        }
    }
}

impl CredentialStore for KeyringStore {
    fn load(&self, id: &str) -> Option<Credentials> {
        let secret = Zeroizing::new(keyring::Entry::new(SERVICE, id).ok()?.get_password().ok()?);
        decode_credentials(&secret).filter(|c| c.receiver_id == id)
    }

    // ponytail: the brief's `save` returns (), so a Credential Manager failure only means the user
    // pairs again next time; change the trait to return Result if that ever matters.
    fn save(&self, c: &Credentials) {
        if let Ok(e) = keyring::Entry::new(SERVICE, &c.receiver_id) {
            let _ = e.set_password(&Zeroizing::new(encode_credentials(c)));
        }
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex32(s: &str) -> Option<[u8; 32]> {
    let b = s.as_bytes();
    if b.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (o, pair) in out.iter_mut().zip(b.chunks(2)) {
        *o = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(out)
}

/// Line format: `v1`, receiver id, controller id, hex ltsk, hex ltpk, hex peer ltpk.
#[doc(hidden)]
pub fn encode_credentials(c: &Credentials) -> String {
    [VERSION, &c.receiver_id, &c.controller_id, &hex(&c.ltsk), &hex(&c.ltpk), &hex(&c.peer_ltpk)].join("\n")
}

#[doc(hidden)]
pub fn decode_credentials(s: &str) -> Option<Credentials> {
    let f: Vec<&str> = s.split('\n').collect();
    match f.as_slice() {
        [VERSION, rid, cid, ltsk, ltpk, peer] if !rid.is_empty() && !cid.is_empty() => Some(Credentials {
            receiver_id: (*rid).to_owned(),
            controller_id: (*cid).to_owned(),
            ltsk: unhex32(ltsk)?,
            ltpk: unhex32(ltpk)?,
            peer_ltpk: unhex32(peer)?,
        }),
        _ => None,
    }
}
