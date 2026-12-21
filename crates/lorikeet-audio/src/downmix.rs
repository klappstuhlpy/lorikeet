//! Multichannel -> stereo downmix.

const C: f32 = std::f32::consts::FRAC_1_SQRT_2;
/// Default WAVE channel order (as bit values of the channel mask) when no mask is given.
const DEFAULT_ORDER: [u32; 8] = [0x1, 0x2, 0x4, 0x8, 0x10, 0x20, 0x200, 0x400];

/// (left gain, right gain) for one speaker position bit.
fn gains(bit: u32) -> (f32, f32) {
    match bit {
        0x1 => (1.0, 0.0),               // FL
        0x2 => (0.0, 1.0),               // FR
        0x4 => (C, C),                   // FC
        0x8 => (0.0, 0.0), // LFE dropped (stereo sinks have no sub; avoids boom/clipping)
        0x10 | 0x200 | 0x40 => (C, 0.0), // BL, SL, FLC
        0x20 | 0x400 | 0x80 => (0.0, C), // BR, SR, FRC
        0x100 => (0.5, 0.5), // BC
        _ => (0.0, 0.0),
    }
}

/// Downmix interleaved `channels`-channel f32 frames to interleaved stereo.
///
/// 1 channel is duplicated, 2 passes through. For 3+ channels the layout comes from the
/// WAVEFORMATEXTENSIBLE `mask` (0 = standard order FL FR FC LFE BL BR SL SR), centre and
/// surrounds are mixed in at -3 dB, LFE is dropped, and the result is scaled by
/// 1/max(sum of gains) so full-scale input never exceeds 1.0.
pub fn downmix_to_stereo(frames: &[f32], channels: usize, mask: u32) -> Vec<f32> {
    match channels {
        0 => return Vec::new(),
        1 => return frames.iter().flat_map(|&s| [s, s]).collect(),
        2 => return frames.to_vec(),
        _ => {}
    }
    let positions: Vec<u32> = if mask != 0 {
        (0..32)
            .map(|b| 1u32 << b)
            .filter(|b| mask & b != 0)
            .collect()
    } else {
        DEFAULT_ORDER.to_vec()
    };
    let g: Vec<(f32, f32)> = (0..channels)
        .map(|i| positions.get(i).map_or((0.0, 0.0), |&b| gains(b)))
        .collect();
    let (sl, sr) = g.iter().fold((0.0, 0.0), |a, x| (a.0 + x.0, a.1 + x.1));
    let scale = 1.0 / sl.max(sr).max(1.0);
    let mut out = Vec::with_capacity(frames.len() / channels * 2);
    for f in frames.chunks_exact(channels) {
        let (mut l, mut r) = (0.0, 0.0);
        for (s, (gl, gr)) in f.iter().zip(&g) {
            l += s * gl;
            r += s * gr;
        }
        out.push(l * scale);
        out.push(r * scale);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centre_only_5_1() {
        let out = downmix_to_stereo(&[0.0, 0.0, 1.0, 0.0, 0.0, 0.0], 6, 0x3F);
        let want = C / (1.0 + 2.0 * C);
        assert!(
            (out[0] - want).abs() < 1e-6 && (out[1] - want).abs() < 1e-6,
            "{out:?}"
        );
    }

    #[test]
    fn mono_and_stereo() {
        assert_eq!(
            downmix_to_stereo(&[0.5, -0.5], 1, 0),
            [0.5, 0.5, -0.5, -0.5]
        );
        assert_eq!(downmix_to_stereo(&[0.1, 0.2], 2, 0), [0.1, 0.2]);
    }

    #[test]
    fn full_scale_never_clips() {
        for (ch, mask) in [(6usize, 0x3Fu32), (6, 0), (8, 0x63F), (4, 0x33), (3, 0)] {
            let out = downmix_to_stereo(&vec![1.0; ch], ch, mask);
            assert!(out.iter().all(|v| v.abs() <= 1.0 + 1e-6), "{ch} {out:?}");
        }
    }
}
