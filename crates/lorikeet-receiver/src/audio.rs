//! Mirroring sound: RTP packets of AES-CBC encrypted AAC-ELD (44.1 kHz stereo, 480 samples).

use aes::cipher::{block_padding::NoPadding, BlockDecryptMut, KeyIvInit};
use rusty_aac::AacDecoder;

/// AudioSpecificConfig: AOT 39 (ER AAC ELD), 44.1 kHz, stereo, 480 samples, no SBR.
const ASC: [u8; 4] = [0xf8, 0xe8, 0x50, 0x00];

pub struct Audio {
    key: [u8; 16],
    iv: [u8; 16],
    decoder: Option<AacDecoder>,
    last: Option<u16>,
}

impl Audio {
    pub fn new(key: &[u8; 16], iv: &[u8; 16]) -> Self {
        Audio {
            key: *key,
            iv: *iv,
            decoder: AacDecoder::with_config_bytes(&ASC).ok(),
            last: None,
        }
    }

    /// The interleaved stereo samples of one data packet. `None` for repeats (senders send
    /// every packet more than once), stragglers and anything that does not decode.
    pub fn packet(&mut self, rtp: &[u8]) -> Option<Vec<f32>> {
        if rtp.len() <= 12 {
            return None;
        }
        let seq = u16::from_be_bytes([rtp[2], rtp[3]]);
        // Newer means at most half the sequence space ahead.
        if self
            .last
            .is_some_and(|l| !(1..0x8000).contains(&seq.wrapping_sub(l)))
        {
            return None;
        }
        self.last = Some(seq);
        let mut body = rtp[12..].to_vec();
        let whole = body.len() / 16 * 16;
        // Each packet starts a fresh CBC chain; a trailing partial block is sent as is.
        cbc::Decryptor::<aes::Aes128>::new(&self.key.into(), &self.iv.into())
            .decrypt_padded_mut::<NoPadding>(&mut body[..whole])
            .ok()?;
        let pcm = self.decoder.as_mut()?.decode(&body, None).ok()?;
        (pcm.channels == 2).then_some(pcm.samples)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::{BlockEncryptMut, KeyIvInit};

    const KEY: [u8; 16] = [3; 16];
    const IV: [u8; 16] = [4; 16];

    fn packet(seq: u16, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![0x80, 0x60];
        p.extend(seq.to_be_bytes());
        p.extend([0; 8]);
        let mut body = payload.to_vec();
        let whole = body.len() / 16 * 16;
        cbc::Encryptor::<aes::Aes128>::new(&KEY.into(), &IV.into())
            .encrypt_padded_mut::<NoPadding>(&mut body[..whole], whole)
            .unwrap();
        p.extend(body);
        p
    }

    /// The AAC-ELD silence frame AirPlay uses, padded so that part of it is encrypted.
    fn silence() -> Vec<u8> {
        let mut s = vec![0x00, 0x68, 0x34, 0x00];
        s.resize(20, 0);
        s
    }

    #[test]
    fn decrypts_and_decodes_one_frame() {
        let mut a = Audio::new(&KEY, &IV);
        let pcm = a.packet(&packet(7, &silence())).expect("decoded");
        assert_eq!(pcm.len(), 480 * 2, "480 stereo frames");
        assert!(pcm.iter().all(|s| s.abs() < 1e-3), "silence");
    }

    #[test]
    fn repeats_old_and_short_packets_are_dropped() {
        let mut a = Audio::new(&KEY, &IV);
        assert!(a.packet(&packet(65_535, &silence())).is_some());
        assert!(a.packet(&packet(65_535, &silence())).is_none(), "resent");
        assert!(a.packet(&packet(65_000, &silence())).is_none(), "old");
        assert!(a.packet(&packet(0, &silence())).is_some(), "wraps around");
        assert!(a.packet(&[0; 12]).is_none());
        assert!(a.packet(&[0; 3]).is_none());
    }
}
