// SPDX-License-Identifier: GPL-3.0-or-later
//
// lorikeet-airplay: AirPlay 2 screen-mirroring sender (control session, mirror video stream,
// screen audio stream, NTP-style timing).
//
// Protocol behaviour derived from the open-source senders in research/doubletake
// (internal/airplay/client.go, mirror.go, audio.go, pairing.go, fairplay.go; LGPL-3.0,
// conveyed under GPL-3.0-or-later) and research/rustplay (crates/tx/src/session.rs,
// session/mirror_flow.rs, mirror_setup.rs, mirror.rs, clock.rs, event.rs; GPL-3.0).
//
// This program is free software: you can redistribute it and/or modify it under the terms of
// the GNU General Public License as published by the Free Software Foundation, either version
// 3 of the License, or (at your option) any later version. It is distributed WITHOUT ANY
// WARRANTY; see <https://www.gnu.org/licenses/>.
#![forbid(unsafe_code)]

mod control;
mod keys;
mod mirror_packet;
mod session;
#[cfg(feature = "testing")]
pub mod testing;
mod timing;

pub use keys::{
    data_stream_key, video_aes_key_iv, CORE_UTILS_MASK, FEATURE_FAIRPLAY,
    FEATURE_STREAM_CONNECTIONS,
};
pub use mirror_packet::{
    avcc_is_keyframe, encode_mirror_packet, new_ctr, ChaChaStream, Ctr, PacketKind, StreamCipher,
    HEADER_LEN,
};
pub use session::{pair, Session, VideoParams, AUDIO_LATENCY_MS, VIDEO_LATENCY_MS};
pub use timing::{boot_now, compact, ntp_at, timing_reply};

pub use lorikeet_discovery::Receiver;
pub use lorikeet_pairing::{CredentialStore, Credentials, PairError};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AirPlayError {
    #[error("receiver has no address")]
    NoAddress,
    #[error("cannot connect to receiver: {0}")]
    Connect(String),
    /// The receiver went away (socket closed, reset, or stopped answering).
    #[error("receiver disconnected: {0}")]
    Disconnected(String),
    #[error("{what}: receiver answered {status}")]
    Status { what: &'static str, status: u16 },
    #[error("malformed receiver reply: {0}")]
    Protocol(String),
    #[error("pairing: {0}")]
    Pairing(#[from] PairError),
    #[error("FairPlay: {0}")]
    FairPlay(#[from] lorikeet_fairplay::FpError),
    #[error("not supported: {0}")]
    Unsupported(&'static str),
    #[error("invalid argument: {0}")]
    Invalid(&'static str),
    #[error("cancelled")]
    Cancelled,
    #[error("local I/O: {0}")]
    Io(String),
}
