//! Credential persistence in the Windows Credential Manager (via `keyring`), one generic
//! credential per receiver: service "lorikeet", user = receiver id (the id the user chose).
use zeroize::Zeroizing;

use crate::hap::valid_id;
use crate::{CredentialStore, Credentials};

const SERVICE: &str = "lorikeet";
const VERSION: &str = "v2";

pub struct KeyringStore;

/// A save may replace `existing` only if it is the same receiver key (re-pairing the same device,
/// e.g. after a controller key rotation). A different `peer_ltpk` needs an explicit `forget` first,
/// so a device that answered at the wrong moment cannot silently replace a paired Apple TV.
pub fn may_replace(existing: Option<&Credentials>, new: &Credentials) -> bool {
    existing.is_none_or(|e| e.peer_ltpk == new.peer_ltpk)
}

impl CredentialStore for KeyringStore {
    fn load(&self, id: &str) -> Option<Credentials> {
        let secret = Zeroizing::new(keyring::Entry::new(SERVICE, id).ok()?.get_password().ok()?);
        decode_credentials(&secret).filter(|c| c.receiver_id == id)
    }

    // ponytail: the brief's `save` returns (), so a refused or failed write only means the user
    // pairs again next time; change the trait to return Result if callers need to tell.
    fn save(&self, c: &Credentials) {
        if !may_replace(self.load(&c.receiver_id).as_ref(), c) {
            return;
        }
        if let Ok(e) = keyring::Entry::new(SERVICE, &c.receiver_id) {
            let _ = e.set_password(&Zeroizing::new(encode_credentials(c)));
        }
    }

    /// Forgets a receiver (e.g. after `NotPaired`, or before pairing a replaced device).
    fn forget(&self, id: &str) {
        if let Ok(e) = keyring::Entry::new(SERVICE, id) {
            let _ = e.delete_credential();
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

/// Line format: `v2`, receiver id, accessory id, controller id, hex ltsk, hex ltpk, hex peer ltpk.
#[doc(hidden)]
pub fn encode_credentials(c: &Credentials) -> String {
    [
        VERSION,
        &c.receiver_id,
        &c.accessory_id,
        &c.controller_id,
        &hex(&c.ltsk),
        &hex(&c.ltpk),
        &hex(&c.peer_ltpk),
    ]
    .join("\n")
}

#[doc(hidden)]
pub fn decode_credentials(s: &str) -> Option<Credentials> {
    let f: Vec<&str> = s.split('\n').collect();
    match f.as_slice() {
        [VERSION, rid, aid, cid, ltsk, ltpk, peer]
            if [rid, aid, cid].iter().all(|i| valid_id(i.as_bytes())) =>
        {
            Some(Credentials {
                receiver_id: (*rid).to_owned(),
                accessory_id: (*aid).to_owned(),
                controller_id: (*cid).to_owned(),
                ltsk: unhex32(ltsk)?,
                ltpk: unhex32(ltpk)?,
                peer_ltpk: unhex32(peer)?,
            })
        }
        _ => None,
    }
}
