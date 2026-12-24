//! System-audio capture (WASAPI loopback) and ALAC frame encoding.
#![deny(unsafe_op_in_unsafe_fn)]

use std::time::Duration;

mod alac;
mod downmix;
pub use downmix::downmix_to_stereo;
mod resample;

pub use resample::Resampler;

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("invalid PCM input: {0}")]
    InvalidInput(&'static str),
    #[error("audio device error: {0}")]
    Device(String),
}

pub const SAMPLE_RATE: u32 = 44_100;
pub const ALAC_FRAME_SAMPLES: usize = 352;

/// Interleaved stereo i16 at 44.1 kHz. `pts` is relative to the first chunk (monotonic).
///
/// WASAPI loopback delivers NO packets while nothing is playing, so `pts` can jump
/// forward across silence. AirPlay needs a steady stream: the caller should fill such
/// gaps with [`PcmChunk::silence`].
#[derive(Debug, Clone)]
pub struct PcmChunk {
    pub samples: Vec<i16>,
    pub pts: Duration,
}

impl PcmChunk {
    /// `frames` stereo sample-frames of digital silence.
    pub fn silence(frames: usize, pts: Duration) -> Self {
        Self {
            samples: vec![0; frames * 2],
            pts,
        }
    }
}

/// Encode one AirPlay ALAC packet from up to 352 stereo frames (<= 704 interleaved i16).
/// Shorter input is zero-padded. Invalid input (odd length, longer than 704) returns an
/// empty Vec, never panics; use [`try_encode_alac_frame`] to get the error.
pub fn encode_alac_frame(pcm: &[i16]) -> Vec<u8> {
    try_encode_alac_frame(pcm).unwrap_or_default()
}

pub fn try_encode_alac_frame(pcm: &[i16]) -> Result<Vec<u8>, AudioError> {
    let buf = padded_frame(pcm)?;
    let mut out = Vec::with_capacity(1500);
    alac::AlacEncoder::new(ALAC_FRAME_SAMPLES).encode(&buf, &mut out)?;
    Ok(out)
}

/// Like [`try_encode_alac_frame`] but always the uncompressed (verbatim) ALAC frame.
/// Bring-up switch (`LORIKEET_ALAC=verbatim` in the CLI): rules out the compressed path
/// when a receiver plays noise or nothing.
pub fn try_encode_alac_frame_verbatim(pcm: &[i16]) -> Result<Vec<u8>, AudioError> {
    let buf = padded_frame(pcm)?;
    let mut out = Vec::with_capacity(1500);
    alac::encode_verbatim(&mut out, &buf, ALAC_FRAME_SAMPLES);
    Ok(out)
}

fn padded_frame(pcm: &[i16]) -> Result<[i16; ALAC_FRAME_SAMPLES * 2], AudioError> {
    const N: usize = ALAC_FRAME_SAMPLES * 2;
    if !pcm.len().is_multiple_of(2) {
        return Err(AudioError::InvalidInput(
            "odd number of samples (need interleaved stereo)",
        ));
    }
    if pcm.len() > N {
        return Err(AudioError::InvalidInput("more than 352 stereo frames"));
    }
    let mut buf = [0i16; N];
    buf[..pcm.len()].copy_from_slice(pcm);
    Ok(buf)
}

#[cfg(windows)]
mod loopback;
#[cfg(windows)]
pub use loopback::{start_loopback, start_loopback_on};
#[cfg(windows)]
mod mute;
#[cfg(windows)]
pub use mute::{mute_output, Muted};
