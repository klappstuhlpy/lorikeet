/// Streaming linear-interpolation resampler for interleaved f32.
///
/// ponytail: linear (no anti-alias filter); 48k->44.1k on a system mix is fine for
/// mirroring. Upgrade to windowed-sinc if audible aliasing is reported.
pub struct Resampler {
    channels: usize,
    step: f64,
    pos: f64,
    prev: Option<Vec<f32>>,
}

impl Resampler {
    pub fn new(from_hz: u32, to_hz: u32, channels: usize) -> Self {
        Self {
            channels,
            step: f64::from(from_hz) / f64::from(to_hz),
            pos: 0.0,
            prev: None,
        }
    }

    /// Feed interleaved frames; returns resampled interleaved frames. State carries
    /// across calls so chunk boundaries are seamless.
    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        let ch = self.channels;
        let n = input.len() / ch;
        if n == 0 {
            return Vec::new();
        }
        let prev = self.prev.take().unwrap_or_else(|| input[..ch].to_vec());
        // virtual sequence: [prev, input...]; index i -> frame i
        let frame = |i: usize, c: usize| {
            if i == 0 {
                prev[c]
            } else {
                input[(i - 1) * ch + c]
            }
        };
        let mut out = Vec::with_capacity((n as f64 / self.step) as usize * ch + ch);
        while (self.pos as usize) < n {
            let i = self.pos as usize;
            let f = (self.pos - i as f64) as f32;
            for c in 0..ch {
                out.push(frame(i, c) * (1.0 - f) + frame(i + 1, c) * f);
            }
            self.pos += self.step;
        }
        self.pos -= n as f64;
        self.prev = Some(input[(n - 1) * ch..n * ch].to_vec());
        out
    }
}
