//! `send` pipeline end to end against the fake receiver: synthetic GPU frames -> hardware (or
//! software) H.264 encoder -> AirPlay session. Needs a D3D11 device; no real Apple TV.
use std::time::{Duration, Instant};

use lorikeet_airplay::testing::{FakeOptions, FakeReceiver};
use lorikeet_capture::Frame;
use lorikeet_cli::{exit_code, mirror, SendError, SendOptions, Video};
use lorikeet_encode::{Encoder, EncoderConfig};
use tokio::sync::{mpsc, oneshot};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

const W: u32 = 640;
const H: u32 = 360;
const OPTS: SendOptions = SendOptions { fps: 30, bitrate_kbps: 2000, verbatim_alac: false };

/// A BGRA frame with a moving bar, like a changing desktop.
fn frame(dev: &ID3D11Device, i: u32) -> Frame {
    let mut px = vec![0u8; (W * H * 4) as usize];
    for (n, p) in px.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = n as u32 % W;
        let v = if (x + i * 16) % W < 64 { 255 } else { (x / 3) as u8 };
        p.copy_from_slice(&[v, v / 2, 200, 255]);
    }
    let desc = D3D11_TEXTURE2D_DESC {
        Width: W,
        Height: H,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
        ..Default::default()
    };
    let init = D3D11_SUBRESOURCE_DATA { pSysMem: px.as_ptr().cast(), SysMemPitch: W * 4, SysMemSlicePitch: 0 };
    let mut tex = None;
    unsafe { dev.CreateTexture2D(&desc, Some(&init), Some(&mut tex)) }.unwrap();
    // Absolute like capture's QPC time; the pipeline rebases to the first frame.
    Frame { texture: tex.unwrap(), width: W, height: H, pts: Duration::from_secs(9000) + Duration::from_secs(1) * i / 30 }
}

/// Encoder plus `n` frames queued at 30 fps by a background task (then the "desktop" idles).
fn video(n: u32) -> (Video, tokio::task::JoinHandle<mpsc::Sender<Frame>>) {
    let encoder = Encoder::new(EncoderConfig { width: W, height: H, fps: 30, bitrate_kbps: OPTS.bitrate_kbps }).unwrap();
    let dev = encoder.device().clone();
    let first = frame(&dev, 0);
    let frames: Vec<Frame> = (1..n).map(|i| frame(&dev, i)).collect();
    let (tx, rx) = mpsc::channel(4);
    let feeder = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(33));
        for f in frames {
            tick.tick().await;
            let _ = tx.send(f).await;
        }
        tx // keep the channel open: capture stays alive while idle
    });
    (Video { encoder, first, frames: rx }, feeder)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_streams_codec_config_and_video_then_stops_cleanly() {
    let f = FakeReceiver::start(FakeOptions::default()).await;
    let (v, feeder) = video(45);
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let driver = async {
        let streamed = f.wait_until(|s| s.codec_configs >= 1 && s.video_frames >= 30, Duration::from_secs(10)).await;
        assert!(streamed, "{:?}", f.stats());
        let _tx = feeder.await.unwrap(); // all 45 frames handed over; the desktop is now idle
        let idle_from = f.stats().video_frames;
        // Idle desktop: the last frame is re-encoded at least once a second.
        assert!(f.wait_until(|s| s.video_frames >= idle_from + 2, Duration::from_millis(3500)).await, "{:?}", f.stats());
        stop_tx.send(()).unwrap(); // Ctrl-C
        _tx
    };
    let stop = async {
        let _ = stop_rx.await;
    };
    let (res, _tx) = tokio::join!(mirror(&f.receiver, &f.credentials, v, None, OPTS, stop), driver);
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(exit_code(&res), 0);
    let st = f.stats();
    assert_eq!(st.log.last().map(String::as_str), Some("TEARDOWN"), "{:?}", st.log);
    assert!(st.codec_configs >= 1);
    assert!(st.keyframes >= 2, "keyframe on connect and every 2 s: {st:?}");
    assert_eq!(st.decrypted_frames, st.video_frames, "every frame decrypts as AVCC: {st:?}");
    // No loopback source at all: the audio clock still runs on silence.
    assert!(st.audio_packets > 100, "{st:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn receiver_drop_exits_2_with_receiver_disconnected_within_5s() {
    let f = FakeReceiver::start(FakeOptions::default()).await;
    let (v, _feeder) = video(300);
    let mut gone_at = None;
    let driver = async {
        assert!(f.wait_until(|s| s.video_frames >= 5, Duration::from_secs(10)).await, "{:?}", f.stats());
        gone_at = Some(Instant::now());
        f.disconnect();
    };
    let never = std::future::pending::<()>();
    let (res, ()) = tokio::join!(
        async { tokio::time::timeout(Duration::from_secs(20), mirror(&f.receiver, &f.credentials, v, None, OPTS, never)).await.expect("mirror ended") },
        driver
    );
    let took = gone_at.unwrap().elapsed();
    assert!(took < Duration::from_secs(5), "{took:?}");
    assert!(matches!(res, Err(SendError::Disconnected(_))), "{res:?}");
    assert_eq!(exit_code(&res), 2);
    assert_eq!(res.unwrap_err().to_string(), "receiver disconnected");
}
