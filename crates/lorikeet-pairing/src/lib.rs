#![forbid(unsafe_code)]
//! HAP pairing for AirPlay senders: PIN pair-setup, transient pair-setup, pair-verify, credential store.
mod hap;
mod store;

pub use hap::{
    control_keys, pair_pin_start, pair_setup_pin, pair_setup_transient, pair_verify, srp_client, SrpClientProof, HKP_LEGACY, HKP_SCREEN_CAPTURE, HKP_TRANSIENT,
    SCREEN_CAPTURE_ACL,
};
pub use store::{decode_credentials, encode_credentials, KeyringStore};

use zeroize::{Zeroize, ZeroizeOnDrop};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PairError {
    #[error("wrong PIN")]
    BadPin,
    #[error("receiver does not know this controller (pair again)")]
    NotPaired,
    #[error("receiver asks to wait {retry_after_secs} s before retrying")]
    Backoff { retry_after_secs: u64 },
    #[error("receiver rejected pairing (HAP error {0})")]
    Rejected(u8),
    #[error("receiver could not be authenticated: {0}")]
    Unauthenticated(&'static str),
    #[error("malformed pairing reply: {0}")]
    Protocol(&'static str),
    #[error("transport: {0}")]
    Transport(String),
}

/// One HTTP-style POST on the receiver's control connection; returns the response body.
#[allow(async_fn_in_trait)]
pub trait Transport {
    async fn post(&mut self, path: &str, content_type: &str, body: Vec<u8>) -> Result<Vec<u8>, PairError>;
}

#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct Credentials {
    pub receiver_id: String,
    pub controller_id: String,
    pub ltsk: [u8; 32],
    pub ltpk: [u8; 32],
    pub peer_ltpk: [u8; 32],
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("receiver_id", &self.receiver_id)
            .field("controller_id", &self.controller_id)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct SessionKeys {
    pub shared: [u8; 32],
    pub control_write: [u8; 32],
    pub control_read: [u8; 32],
    pub secret: Vec<u8>,
}

impl std::fmt::Debug for SessionKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionKeys { .. }")
    }
}

pub trait CredentialStore {
    fn load(&self, id: &str) -> Option<Credentials>;
    fn save(&self, c: &Credentials);
}
