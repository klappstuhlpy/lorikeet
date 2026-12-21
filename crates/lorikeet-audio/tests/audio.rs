use lorikeet_audio::*;

fn sine() -> Vec<i16> {
    (0..ALAC_FRAME_SAMPLES)
        .flat_map(|i| {
            let t = i as f64 / 44100.0;
            [
                ((2.0 * std::f64::consts::PI * 440.0 * t).sin() * 16000.0) as i16,
                ((2.0 * std::f64::consts::PI * 659.25 * t).sin() * 12000.0) as i16,
            ]
        })
        .collect()
}

/// Golden vector: regression fixture for a 352-frame stereo sine (see fixtures/README.md).
#[test]
fn alac_golden_sine() {
    let out = encode_alac_frame(&sine());
    assert_eq!(out, include_bytes!("fixtures/alac_sine_352.bin"));
}

#[test]
fn alac_header_matches_reference() {
    let out = encode_alac_frame(&sine());
    // CPE, tag 0, explicit 352 sample count, compressed (flags 8): doubletake/rustplay layout.
    assert_eq!(&out[..6], [0x20, 0x00, 0x10, 0x00, 0x00, 0x02]);
    assert!(out.len() < 1024);
}

#[test]
fn alac_noise_falls_back_to_verbatim() {
    let mut s = 0x4d595df4u32;
    let pcm: Vec<i16> = (0..704)
        .map(|_| {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            (s >> 16) as u16 as i16
        })
        .collect();
    let out = encode_alac_frame(&pcm);
    assert_eq!(&out[..6], [0x20, 0x00, 0x12, 0x00, 0x00, 0x02]);
    assert_eq!(out.len(), (23 + 32 + 704 * 16 + 3usize).div_ceil(8));
    // The bring-up switch produces the same verbatim frame for any input.
    assert_eq!(try_encode_alac_frame_verbatim(&pcm).unwrap(), out);
    let quiet = try_encode_alac_frame_verbatim(&[]).unwrap();
    assert_eq!((&quiet[..6], quiet.len()), (&out[..6], out.len()));
}

#[test]
fn alac_short_input_is_zero_padded() {
    let mut full = sine();
    full.truncate(100);
    let short = try_encode_alac_frame(&full).unwrap();
    full.resize(704, 0);
    assert_eq!(short, encode_alac_frame(&full));
}

#[test]
fn alac_bad_lengths_err_not_panic() {
    assert!(try_encode_alac_frame(&[0; 3]).is_err());
    assert!(try_encode_alac_frame(&[0; 706]).is_err());
    assert!(encode_alac_frame(&[0; 3]).is_empty());
}

#[test]
fn silence_chunk() {
    let c = PcmChunk::silence(441, std::time::Duration::from_millis(5));
    assert_eq!(c.samples.len(), 882);
    assert!(c.samples.iter().all(|&s| s == 0));
}

#[test]
fn resample_48k_to_44k1_ratio_and_frequency() {
    let n = 48_000usize;
    let input: Vec<f32> = (0..n)
        .flat_map(|i| {
            let v = (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48000.0).sin();
            [v, v]
        })
        .collect();
    let mut r = Resampler::new(48_000, 44_100, 2);
    // feed in odd-sized pieces to exercise carry-over
    let mut out = Vec::new();
    for c in input.chunks(2 * 997) {
        out.extend(r.process(c));
    }
    let frames = out.len() / 2;
    assert!((frames as i64 - 44_100).abs() <= 2, "frames {frames}");
    let left: Vec<f32> = out.iter().step_by(2).copied().collect();
    let crossings = left
        .windows(2)
        .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
        .count();
    assert!(
        (crossings as i64 - 1000).abs() <= 1,
        "crossings {crossings}"
    );
}

#[cfg(windows)]
#[test]
#[ignore = "needs a desktop audio endpoint"]
fn loopback_runs() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut rx = start_loopback().expect("loopback opens");
        let beep = std::process::Command::new("powershell")
            .args(["-NoProfile", "-c", "[console]::beep(440,1500)"])
            .spawn();
        let end = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        let (mut chunks, mut frames, mut last) = (0, 0usize, std::time::Duration::ZERO);
        while let Ok(Some(c)) = tokio::time::timeout_at(end, rx.recv()).await {
            assert_eq!(c.samples.len() % 2, 0);
            assert!(c.pts >= last, "pts monotonic");
            last = c.pts;
            chunks += 1;
            frames += c.samples.len() / 2;
        }
        println!("loopback: {chunks} chunks, {frames} frames in ~2s");
        if let Ok(mut b) = beep {
            let _ = b.wait();
        }
    });
}
