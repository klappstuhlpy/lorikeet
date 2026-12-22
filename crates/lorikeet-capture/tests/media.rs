//! Plays `fixtures/clip.mp4`: one second, 320x240, red with a white bar, a sine tone.
#![cfg(windows)]

use std::time::{Duration, Instant};

use lorikeet_capture::{play, Frame};
use windows::Win32::Graphics::Direct3D11::*;

/// The BGRA bytes of one pixel.
fn pixel(device: &ID3D11Device, f: &Frame, x: u32, y: u32) -> [u8; 4] {
    // SAFETY: copies the texture to a staging one and reads inside its mapped rows.
    unsafe {
        let mut desc = Default::default();
        f.texture.GetDesc(&mut desc);
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging = None;
        device
            .CreateTexture2D(&desc, None, Some(&mut staging))
            .unwrap();
        let staging = staging.unwrap();
        let context = device.GetImmediateContext().unwrap();
        context.CopyResource(&staging, &f.texture);
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        context
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map))
            .unwrap();
        let at = y as usize * map.RowPitch as usize + x as usize * 4;
        let px = *map.pData.cast::<u8>().add(at).cast::<[u8; 4]>();
        context.Unmap(&staging, 0);
        px
    }
}

fn is_red([b, g, r, _]: [u8; 4]) -> bool {
    r > 180 && g < 90 && b < 90
}

#[tokio::test]
async fn a_file_delivers_frames_and_sound_in_real_time() {
    let device = lorikeet_capture::create_device().unwrap();
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/clip.mp4");
    let start = Instant::now();
    let mut p = play(path.as_ref(), &device, || false).unwrap();
    let first: Frame = p.frames.recv().await.expect("a frame");
    assert_eq!((first.width, first.height), (320, 240));
    // Right way up: red at the bottom, the white bar near the top left.
    assert!(is_red(pixel(&device, &first, 160, 200)));
    assert!(!is_red(pixel(&device, &first, 8, 20)));

    let mut audio = p.audio;
    let (mut samples, mut loud) = (0, false);
    while let Some(c) = audio.recv().await {
        samples += c.samples.len();
        loud |= c.samples.iter().any(|s| s.unsigned_abs() > 1000);
    }
    // About a second of 44.1 kHz stereo, not delivered faster than it plays.
    assert!((60_000..120_000).contains(&samples), "{samples}");
    assert!(loud);
    assert!(start.elapsed() > Duration::from_millis(700));
}

#[tokio::test]
async fn a_file_that_is_no_media_is_refused() {
    let device = lorikeet_capture::create_device().unwrap();
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
    assert!(play(path.as_ref(), &device, || false).is_err());
}
