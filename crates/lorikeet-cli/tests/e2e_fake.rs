//! `send` pipeline end to end against the fake receiver: synthetic GPU frames -> hardware (or
//! software) H.264 encoder -> AirPlay session. Needs a D3D11 device; no real Apple TV.
use std::time::{Duration, Instant};

use lorikeet_airplay::testing::{FakeOptions, FakeReceiver, FakeStats};
use lorikeet_airplay::{AUDIO_LATENCY_MS, VIDEO_LATENCY_MS};
use lorikeet_audio::PcmChunk;
use lorikeet_capture::Frame;
use lorikeet_cli::{
    exit_code, mirror, mirror_notify, Controls, Live, NewSource, SendError, SendOptions, Video,
};
use lorikeet_encode::{Encoder, EncoderConfig};
use tokio::sync::{mpsc, oneshot};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

const W: u32 = 640;
const H: u32 = 360;
const OPTS: SendOptions = SendOptions {
    fps: 30,
    bitrate_kbps: 2000,
    verbatim_alac: false,
};

/// A BGRA frame with a moving bar, like a changing desktop.
fn frame(dev: &ID3D11Device, i: u32) -> Frame {
    let mut px = vec![0u8; (W * H * 4) as usize];
    for (n, p) in px.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = n as u32 % W;
        let v = if (x + i * 16) % W < 64 {
            255
        } else {
            (x / 3) as u8
        };
        p.copy_from_slice(&[v, v / 2, 200, 255]);
    }
    let desc = D3D11_TEXTURE2D_DESC {
        Width: W,
        Height: H,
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
        SysMemPitch: W * 4,
        SysMemSlicePitch: 0,
    };
    let mut tex = None;
    unsafe { dev.CreateTexture2D(&desc, Some(&init), Some(&mut tex)) }.unwrap();
    // Absolute like capture's QPC time; the pipeline rebases to the first frame.
    Frame {
        texture: tex.unwrap(),
        width: W,
        height: H,
        pts: Duration::from_secs(9000) + Duration::from_secs(1) * i / 30,
    }
}

/// Encoder plus `n` frames queued at 30 fps by a background task (then the "desktop" idles).
/// `None` (test skipped) on a machine without a D3D11/Media Foundation H.264 encoder.
fn video(n: u32) -> Option<(Video, tokio::task::JoinHandle<mpsc::Sender<Frame>>)> {
    let encoder = match Encoder::new(EncoderConfig {
        width: W,
        height: H,
        fps: 30,
        bitrate_kbps: OPTS.bitrate_kbps,
    }) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("SKIPPED: no D3D11 H.264 encoder ({e})");
            return None;
        }
    };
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
    Some((
        Video {
            encoder,
            first,
            frames: rx,
        },
        feeder,
    ))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_streams_codec_config_and_video_then_stops_cleanly() {
    let f = FakeReceiver::start(FakeOptions::default()).await;
    let Some((v, feeder)) = video(45) else { return };
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let driver = async {
        let streamed = f
            .wait_until(
                |s| s.codec_configs >= 1 && s.video_frames >= 30,
                Duration::from_secs(10),
            )
            .await;
        assert!(streamed, "{:?}", f.stats());
        let _tx = feeder.await.unwrap(); // all 45 frames handed over; the desktop is now idle
        let idle_from = f.stats().video_frames;
        // Idle desktop: the last frame is re-encoded at least once a second.
        assert!(
            f.wait_until(
                |s| s.video_frames >= idle_from + 2,
                Duration::from_millis(3500)
            )
            .await,
            "{:?}",
            f.stats()
        );
        stop_tx.send(()).unwrap(); // Ctrl-C
        _tx
    };
    let stop = async {
        let _ = stop_rx.await;
    };
    let (res, _tx) = tokio::join!(
        mirror(&f.receiver, &f.credentials, v, None, OPTS, stop),
        driver
    );
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(exit_code(&res), 0);
    let st = f.stats();
    assert_eq!(
        st.log.last().map(String::as_str),
        Some("TEARDOWN"),
        "{:?}",
        st.log
    );
    assert!(st.codec_configs >= 1);
    assert!(
        st.keyframes >= 2,
        "keyframe on connect and every 2 s: {st:?}"
    );
    assert_eq!(
        st.decrypted_frames, st.video_frames,
        "every frame decrypts as AVCC: {st:?}"
    );
    // No loopback source at all: the audio clock still runs on silence.
    assert!(st.audio_packets > 100, "{st:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn receiver_drop_exits_2_with_receiver_disconnected_within_5s() {
    let f = FakeReceiver::start(FakeOptions::default()).await;
    let Some((v, _feeder)) = video(300) else {
        return;
    };
    let mut gone_at = None;
    let driver = async {
        assert!(
            f.wait_until(|s| s.video_frames >= 5, Duration::from_secs(10))
                .await,
            "{:?}",
            f.stats()
        );
        gone_at = Some(Instant::now());
        f.disconnect();
    };
    let never = std::future::pending::<()>();
    let (res, ()) = tokio::join!(
        async {
            tokio::time::timeout(
                Duration::from_secs(20),
                mirror(&f.receiver, &f.credentials, v, None, OPTS, never),
            )
            .await
            .expect("mirror ended")
        },
        driver
    );
    let took = gone_at.unwrap().elapsed();
    assert!(took < Duration::from_secs(5), "{took:?}");
    assert!(matches!(res, Err(SendError::Disconnected(_))), "{res:?}");
    assert_eq!(exit_code(&res), 2);
    assert_eq!(res.unwrap_err().to_string(), "receiver disconnected");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ctrl_c_during_connect_exits_0_and_leaks_no_tasks() {
    let slow = FakeOptions {
        video_setup_delay: Duration::from_secs(10),
        ..FakeOptions::default()
    };
    let f = FakeReceiver::start(slow).await;
    let Some((v, _feeder)) = video(3) else { return };
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let driver = async {
        // Connect is now stuck waiting for the video SETUP reply.
        assert!(
            f.wait_until(
                |s| s.log.iter().any(|l| l == "SETUP video"),
                Duration::from_secs(5)
            )
            .await,
            "{:?}",
            f.stats()
        );
        stop_tx.send(()).unwrap();
        Instant::now()
    };
    let stop = async {
        let _ = stop_rx.await;
    };
    let (res, stopped_at) = tokio::join!(
        mirror(&f.receiver, &f.credentials, v, None, OPTS, stop),
        driver
    );
    assert!(
        stopped_at.elapsed() < Duration::from_secs(1),
        "stop honoured promptly"
    );
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(exit_code(&res), 0);
    assert_eq!(f.stats().video_frames, 0);
    // The half-built session's timing responder (a background task) is gone.
    let port = f.stats().sender_timing_port;
    assert_ne!(port, 0);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let probe = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut req = [0u8; 32];
    req[..2].copy_from_slice(&[0x80, 0xd2]);
    let _ = probe.send_to(&req, ("127.0.0.1", port)).await;
    let mut buf = [0u8; 64];
    let answer = tokio::time::timeout(Duration::from_millis(300), probe.recv_from(&mut buf)).await;
    assert!(
        !matches!(answer, Ok(Ok(_))),
        "timing responder still running after cancelled connect"
    );
}

/// The ~1 s delay seen on a real Apple TV: every timestamp was late by the time the session took
/// to set up. Frames and audio are captured all through a slow connect here, as with a real
/// desktop, and must still be due one playout latency after their capture.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_connect_does_not_delay_the_stream() {
    let slow = FakeOptions {
        video_setup_delay: Duration::from_millis(1200),
        ..FakeOptions::default()
    };
    let f = FakeReceiver::start(slow).await;
    let encoder = match Encoder::new(EncoderConfig {
        width: W,
        height: H,
        fps: 30,
        bitrate_kbps: OPTS.bitrate_kbps,
    }) {
        Ok(e) => e,
        Err(e) => return eprintln!("SKIPPED: no D3D11 H.264 encoder ({e})"),
    };
    let dev = encoder.device().clone();
    let live = move || Frame::black(&dev, W, H).unwrap(); // stamped with the current time
    let (tx, frames) = mpsc::channel(4);
    let video = Video {
        encoder,
        first: live(),
        frames,
    };
    let (pcm_tx, pcm) = mpsc::channel(64);
    let feeder = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(10));
        for i in 0..2000u32 {
            tick.tick().await;
            // Like WGC and the loopback: a full channel drops the new item.
            let _ = pcm_tx.try_send(PcmChunk::silence(441, Duration::ZERO));
            if i % 3 == 0 {
                let _ = tx.try_send(live());
            }
        }
    });
    let stop = async {
        let streamed = |s: &FakeStats| s.video_frames >= 40 && s.audio_packets >= 200;
        assert!(f.wait_until(streamed, Duration::from_secs(15)).await);
    };
    let res = mirror(&f.receiver, &f.credentials, video, Some(pcm), OPTS, stop).await;
    feeder.abort();
    assert!(res.is_ok(), "{res:?}");
    let st = f.stats();
    let median = |v: &[f64]| {
        let mut v = v.to_vec();
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    let max = |v: &[f64]| v.iter().copied().fold(f64::MIN, f64::max);
    let (video, audio) = (&st.video_leads_ms, &st.audio_leads_ms);
    println!(
        "lead in ms, median/max: video {:.1}/{:.1}, audio {:.1}/{:.1}",
        median(video),
        max(video),
        median(audio),
        max(audio)
    );
    let (v, a) = (f64::from(VIDEO_LATENCY_MS), f64::from(AUDIO_LATENCY_MS));
    assert!(max(video) <= v + 2.0, "{video:?}");
    assert!(median(video) > v / 2.0, "{video:?}");
    assert!(max(audio) <= a + 60.0, "{audio:?}");
    assert!(median(audio) > a / 2.0, "{audio:?}");
}

/// Pause freezes the picture but keeps the session fed; a new source takes over in the same
/// session; when that source ends (window closed) the receiver gets its TEARDOWN.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_source_switch_and_source_end_keep_one_session() {
    let f = FakeReceiver::start(FakeOptions::default()).await;
    let Some((v, _feeder)) = video(3000) else {
        return;
    };
    let dev = v.encoder.device().clone();
    let controls = std::sync::Arc::new(Controls::default());
    let (src_tx, sources) = mpsc::channel(1);
    let live = Live {
        controls: controls.clone(),
        sources,
    };
    let driver = async {
        let more = |n: u64, t| f.wait_until(move |s| s.video_frames as u64 >= n, t);
        let count = || f.stats().video_frames as u64;
        assert!(more(20, Duration::from_secs(10)).await, "{:?}", f.stats());
        controls.set_paused(true);
        tokio::time::sleep(Duration::from_millis(300)).await;
        let at = count();
        tokio::time::sleep(Duration::from_millis(2500)).await;
        let paused = count() - at;
        assert!((1..=4).contains(&paused), "{paused} frames while paused");
        controls.set_paused(false);
        assert!(more(count() + 20, Duration::from_secs(3)).await);

        let black = Frame::black(&dev, 320, 200).unwrap();
        let (tx, frames) = mpsc::channel(1);
        let (taken, was_taken) = oneshot::channel();
        let new = NewSource {
            first: black,
            frames,
            taken,
        };
        assert!(src_tx.send(new).await.is_ok());
        was_taken.await.unwrap();
        let at = count();
        assert!(
            more(at + 3, Duration::from_secs(5)).await,
            "{:?}",
            f.stats()
        );
        drop(tx); // the window was closed
    };
    let never = std::future::pending::<()>();
    let (res, ()) = tokio::join!(
        mirror_notify(
            &f.receiver,
            &f.credentials,
            v,
            None,
            OPTS,
            live,
            never,
            |_| {}
        ),
        driver
    );
    assert!(matches!(res, Err(SendError::CaptureEnded)), "{res:?}");
    let st = f.stats();
    assert_eq!(st.log.last().map(String::as_str), Some("TEARDOWN"));
    let setups = st.log.iter().filter(|l| *l == "SETUP video").count();
    assert_eq!(setups, 1, "{:?}", st.log);
    assert_eq!(st.decrypted_frames, st.video_frames);
}

/// The GUI's live switch with real capture: audio-only black, then the primary monitor on the
/// encoder's device, in one session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs an interactive desktop session"]
async fn switches_from_black_to_a_real_monitor() {
    use lorikeet_capture::{Capturer, Target};
    let f = FakeReceiver::start(FakeOptions::default()).await;
    let encoder = Encoder::new(EncoderConfig {
        width: 1920,
        height: 1080,
        fps: 30,
        bitrate_kbps: OPTS.bitrate_kbps,
    })
    .unwrap();
    let dev = encoder.device().clone();
    let (_keep, frames) = mpsc::channel(1);
    let video = Video {
        encoder,
        first: Frame::black(&dev, 1920, 1080).unwrap(),
        frames,
    };
    let (src_tx, sources) = mpsc::channel(1);
    let live = Live {
        controls: Default::default(),
        sources,
    };
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let driver = async {
        let more = |n, t| f.wait_until(move |s| s.video_frames >= n, Duration::from_secs(t));
        assert!(more(3, 10).await, "{:?}", f.stats());
        let (cap, mut frames) =
            Capturer::start_on(Target::Monitor(0), 30, true, Some(&dev)).unwrap();
        let first = frames.recv().await.unwrap();
        println!("monitor {}x{}", first.width, first.height);
        let (taken, was_taken) = oneshot::channel();
        let new = NewSource {
            first,
            frames,
            taken,
        };
        assert!(src_tx.send(new).await.is_ok());
        was_taken.await.unwrap();
        let at = f.stats().video_frames;
        assert!(more(at + 3, 6).await, "{:?}", f.stats());
        stop_tx.send(()).unwrap();
        drop(cap);
    };
    let stop = async {
        let _ = stop_rx.await;
    };
    let (res, ()) = tokio::join!(
        mirror_notify(
            &f.receiver,
            &f.credentials,
            video,
            None,
            OPTS,
            live,
            stop,
            |_| {}
        ),
        driver
    );
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(f.stats().decrypted_frames, f.stats().video_frames);
}

/// The GUI mutes the PC only for a receiver that actually gets the sound.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connected_reports_whether_the_receiver_takes_sound() {
    for core_utils in [true, false] {
        let f = FakeReceiver::start(FakeOptions {
            core_utils,
            ..FakeOptions::default()
        })
        .await;
        let Some((v, _feed)) = video(1) else { return };
        let live = Live {
            controls: Default::default(),
            sources: mpsc::channel(1).1,
        };
        let (stop_tx, stop) = oneshot::channel::<()>();
        let mut told = None;
        let res = mirror_notify(
            &f.receiver,
            &f.credentials,
            v,
            None,
            OPTS,
            live,
            async {
                let _ = stop.await;
            },
            |sound| {
                told = Some(sound);
                let _ = stop_tx.send(());
            },
        )
        .await;
        assert!(res.is_ok(), "{res:?}");
        assert_eq!(told, Some(core_utils));
    }
}
