//! Software-MFT fallback (own test binary: the env var is process-wide).
use std::time::{Duration, Instant};

use lorikeet_capture::Frame;
use lorikeet_encode::{Encoder, EncoderConfig};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

#[test]
fn software_fallback_encodes() {
    // SAFETY-free on edition 2021; this binary has a single test, so no concurrent env access.
    std::env::set_var("LORIKEET_SOFTWARE_ENCODER", "1");
    let mut enc = Encoder::new(EncoderConfig {
        width: 1281, // odd: rounds to 1280
        height: 720,
        fps: 30,
        bitrate_kbps: 4000,
    })
    .unwrap();
    assert!(!enc.is_hardware());
    assert_eq!(enc.encode_size(), (1280, 720));
    let dev = enc.device().clone();
    let mut out = Vec::new();
    let start = Instant::now();
    for i in 0..30u32 {
        let px: Vec<u8> = (0..1281 * 720)
            .flat_map(|p| [(p as u32 + i * 8) as u8, (p / 1281) as u8, 128, 255])
            .collect();
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 1281,
            Height: 720,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            ..Default::default()
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: px.as_ptr().cast(),
            SysMemPitch: 1281 * 4,
            SysMemSlicePitch: 0,
        };
        let mut tex = None;
        unsafe { dev.CreateTexture2D(&desc, Some(&init), Some(&mut tex)) }.unwrap();
        let f = Frame {
            texture: tex.unwrap(),
            width: 1281,
            height: 720,
            pts: Duration::from_millis(5000 + i as u64 * 33),
        };
        out.extend(enc.encode(&f).unwrap());
    }
    eprintln!(
        "software: {:.2} ms/frame avg (incl. test frame upload), {} packets",
        start.elapsed().as_secs_f64() * 1000.0 / 30.0,
        out.len()
    );
    assert!(out.len() >= 25, "{} packets", out.len());
    assert!(out[0].is_keyframe);
    assert_eq!(out[0].pts, Duration::ZERO);
    assert_eq!(enc.avcc_config()[0], 1);
    let n = out.len() + enc.flush().unwrap().len();
    assert_eq!(n, 30, "flush returns the frames still in the software MFT");
}
