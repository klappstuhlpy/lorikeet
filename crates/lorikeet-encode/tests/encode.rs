//! GPU / Media Foundation tests: need a D3D11 hardware device (any Windows 10+ desktop).
use std::time::{Duration, Instant};

use lorikeet_capture::Frame;
use lorikeet_encode::{Encoded, Encoder, EncoderConfig};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

fn cfg(width: u32, height: u32) -> EncoderConfig {
    EncoderConfig {
        width,
        height,
        fps: 30,
        bitrate_kbps: 8000,
    }
}

/// A BGRA frame with a diagonal gradient shifted by `i`, plus a moving white bar.
fn frame(dev: &ID3D11Device, w: u32, h: u32, i: u32) -> Frame {
    let mut px = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let o = ((y * w + x) * 4) as usize;
            let bar = (x + i * 16) % w < 64;
            px[o] = if bar { 255 } else { (x + i * 4) as u8 };
            px[o + 1] = if bar { 255 } else { (y + i * 2) as u8 };
            px[o + 2] = if bar { 255 } else { ((x + y) / 4) as u8 };
            px[o + 3] = 255;
        }
    }
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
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
        SysMemPitch: w * 4,
        SysMemSlicePitch: 0,
    };
    let mut tex = None;
    unsafe { dev.CreateTexture2D(&desc, Some(&init), Some(&mut tex)) }.unwrap();
    Frame {
        texture: tex.unwrap(),
        width: w,
        height: h,
        // Absolute, like capture's QPC time; the encoder rebases to the first frame.
        pts: Duration::from_secs(1000) + Duration::from_secs(1) * i / 30,
    }
}

fn nal_types(avcc: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut p = avcc;
    while p.len() >= 4 {
        let n = u32::from_be_bytes([p[0], p[1], p[2], p[3]]) as usize;
        assert!(n > 0 && p.len() >= 4 + n, "bad AVCC length prefix");
        out.push(p[4] & 0x1f);
        p = &p[4 + n..];
    }
    assert!(p.is_empty(), "trailing bytes after last NAL");
    out
}

/// Parameter sets out of an AVCDecoderConfigurationRecord (`[sps..], [pps..]`).
fn parse_avcc_config(c: &[u8]) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    assert_eq!(c[0], 1, "configurationVersion");
    let mut p = 5;
    let take = |count: usize, p: &mut usize| {
        (0..count)
            .map(|_| {
                let n = u16::from_be_bytes([c[*p], c[*p + 1]]) as usize;
                let v = c[*p + 2..*p + 2 + n].to_vec();
                *p += 2 + n;
                v
            })
            .collect::<Vec<_>>()
    };
    let nsps = (c[p] & 0x1f) as usize;
    p += 1;
    let sps = take(nsps, &mut p);
    let npps = c[p] as usize;
    p += 1;
    let pps = take(npps, &mut p);
    (sps, pps)
}

fn to_annexb(nals: &[Vec<u8>], avcc: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for n in nals {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(n);
    }
    let mut p = avcc;
    while p.len() >= 4 {
        let n = u32::from_be_bytes([p[0], p[1], p[2], p[3]]) as usize;
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&p[4..4 + n]);
        p = &p[4 + n..];
    }
    out
}

/// Decodes with the Media Foundation software H.264 decoder; returns (frames, width, height).
fn decode(config: &[u8], packets: &[Encoded]) -> (usize, u32, u32) {
    let (sps, pps) = parse_avcc_config(config);
    let ps: Vec<Vec<u8>> = sps.into_iter().chain(pps).collect();
    unsafe {
        let dec: IMFTransform =
            CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER).unwrap();
        let t = MFCreateMediaType().unwrap();
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).unwrap();
        dec.SetInputType(0, &t, 0).unwrap();
        let set_nv12 = |dec: &IMFTransform| -> (u32, u32) {
            for i in 0.. {
                let t = dec.GetOutputAvailableType(0, i).unwrap();
                if t.GetGUID(&MF_MT_SUBTYPE).unwrap() == MFVideoFormat_NV12 {
                    dec.SetOutputType(0, &t, 0).unwrap();
                    let mut blob = [0u8; 16]; // MFVideoArea: offset x/y (4+4), cx, cy
                    if t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut blob, None)
                        .is_ok()
                    {
                        let cx = i32::from_le_bytes(blob[8..12].try_into().unwrap());
                        let cy = i32::from_le_bytes(blob[12..16].try_into().unwrap());
                        return (cx as u32, cy as u32);
                    }
                    let s = t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap();
                    return ((s >> 32) as u32, s as u32);
                }
            }
            unreachable!()
        };
        let mut size = set_nv12(&dec);
        let mut frames = 0;
        let pull = |dec: &IMFTransform, size: &mut (u32, u32), frames: &mut usize| loop {
            let info = dec.GetOutputStreamInfo(0).unwrap();
            let provides = info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                    as u32
                != 0;
            let sample = if provides {
                None
            } else {
                let s = MFCreateSample().unwrap();
                s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize).unwrap())
                    .unwrap();
                Some(s)
            };
            let mut buf = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(sample),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0;
            let r = dec.ProcessOutput(0, &mut buf, &mut status);
            std::mem::ManuallyDrop::drop(&mut buf[0].pSample);
            std::mem::ManuallyDrop::drop(&mut buf[0].pEvents);
            match r {
                Ok(()) => *frames += 1,
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => *size = set_nv12(dec),
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return,
                Err(e) => panic!("decoder ProcessOutput: {e}"),
            }
        };
        for (i, p) in packets.iter().enumerate() {
            let data = to_annexb(if i == 0 { &ps } else { &[] }, &p.nals_avcc);
            let b = MFCreateMemoryBuffer(data.len() as u32).unwrap();
            let mut ptr = std::ptr::null_mut();
            b.Lock(&mut ptr, None, None).unwrap();
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
            b.Unlock().unwrap();
            b.SetCurrentLength(data.len() as u32).unwrap();
            let s = MFCreateSample().unwrap();
            s.AddBuffer(&b).unwrap();
            s.SetSampleTime((p.pts.as_nanos() / 100) as i64).unwrap();
            dec.ProcessInput(0, &s, 0).unwrap();
            pull(&dec, &mut size, &mut frames);
        }
        dec.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0).unwrap();
        pull(&dec, &mut size, &mut frames);
        (frames, size.0, size.1)
    }
}

#[test]
fn encodes_90_frames_that_decode_at_1080p() {
    let mut enc = Encoder::new(cfg(1920, 1080)).unwrap();
    eprintln!(
        "encoder: {} (hardware: {})",
        enc.encoder_name(),
        enc.is_hardware()
    );
    assert_eq!(enc.encode_size(), (1920, 1080));
    let dev = enc.device().clone();
    let frames: Vec<Frame> = (0..90).map(|i| frame(&dev, 1920, 1080, i)).collect();

    let mut out = Vec::new();
    let mut worst = Duration::ZERO;
    let start = Instant::now();
    for f in &frames {
        let t = Instant::now();
        out.extend(enc.encode(f).unwrap());
        worst = worst.max(t.elapsed());
    }
    let total = start.elapsed();
    eprintln!(
        "90 frames: {:.2} ms/frame avg, {:.2} ms worst, {} packets out",
        total.as_secs_f64() * 1000.0 / 90.0,
        worst.as_secs_f64() * 1000.0,
        out.len()
    );

    assert!(out.len() >= 80, "only {} packets for 90 frames", out.len());
    assert!(out[0].is_keyframe, "first output must be a keyframe");
    assert_eq!(out[0].pts, Duration::ZERO, "pts rebased to the first frame");
    assert!(
        out.windows(2).all(|w| w[0].pts < w[1].pts),
        "pts strictly increasing"
    );
    for p in &out {
        let types = nal_types(&p.nals_avcc);
        assert!(!types.is_empty());
        assert!(
            !types.iter().any(|t| matches!(t, 7..=9)),
            "SPS/PPS/AUD stay out of frames"
        );
        assert_eq!(p.is_keyframe, types.contains(&5));
    }
    // 2 s GOP at 30 fps: a second IDR shows up within 90 frames.
    assert!(
        out.iter().skip(1).any(|p| p.is_keyframe),
        "keyframe interval"
    );

    let config = enc.avcc_config();
    assert_eq!(config[0], 0x01);
    let (sps, pps) = parse_avcc_config(&config);
    assert_eq!(sps.len(), 1);
    assert_eq!(sps[0][0] & 0x1f, 7);
    assert_eq!(pps.len(), 1);
    assert_eq!(pps[0][0] & 0x1f, 8);
    assert_eq!(
        &config[1..4],
        &sps[0][1..4],
        "profile/compat/level copied from SPS"
    );

    let (n, w, h) = decode(&config, &out);
    assert_eq!((w, h), (1920, 1080));
    assert!(n >= out.len() - 2, "decoded {n} of {}", out.len());
}

#[test]
fn request_keyframe_yields_idr_within_two_frames() {
    let mut enc = Encoder::new(cfg(1280, 720)).unwrap();
    let dev = enc.device().clone();
    let mut i = 0;
    let mut next = |enc: &mut Encoder| {
        i += 1;
        enc.encode(&frame(&dev, 1280, 720, i)).unwrap()
    };
    for _ in 0..10 {
        next(&mut enc);
    }
    enc.request_keyframe();
    let mut got = Vec::new();
    for _ in 0..2 {
        got.extend(next(&mut enc));
    }
    assert!(
        got.iter().any(|p| p.is_keyframe),
        "no keyframe within 2 frames"
    );
    enc.set_bitrate(2000);
    assert!(!next(&mut enc).is_empty() || !next(&mut enc).is_empty());
}

#[test]
fn odd_sizes_round_down_to_even() {
    for (w, h, ew, eh) in [(1366, 768, 1366, 768), (2561, 1441, 2560, 1440)] {
        let mut enc = Encoder::new(cfg(w, h)).unwrap();
        assert_eq!(enc.encode_size(), (ew, eh));
        let dev = enc.device().clone();
        let mut out = Vec::new();
        for i in 0..5 {
            out.extend(enc.encode(&frame(&dev, w, h, i)).unwrap());
        }
        assert!(out.first().is_some_and(|p| p.is_keyframe), "{w}x{h}");
    }
}

#[test]
fn frame_of_other_size_is_scaled_not_rejected() {
    let mut enc = Encoder::new(cfg(1280, 720)).unwrap();
    let dev = enc.device().clone();
    let mut out = Vec::new();
    for (i, (w, h)) in [(1280, 720), (1920, 1080), (801, 601), (1280, 720)]
        .into_iter()
        .enumerate()
    {
        out.extend(enc.encode(&frame(&dev, w, h, i as u32)).unwrap());
    }
    assert!(!out.is_empty());
    assert_eq!(enc.encode_size(), (1280, 720));
}

#[test]
fn with_device_shares_the_callers_device() {
    let own = Encoder::new(cfg(640, 480)).unwrap();
    let dev = own.device().clone();
    drop(own);
    let mut enc = Encoder::with_device(cfg(640, 480), &dev).unwrap();
    assert_eq!(enc.device().as_raw(), dev.as_raw());
    let out: Vec<_> = (0..3)
        .flat_map(|i| enc.encode(&frame(&dev, 640, 480, i)).unwrap())
        .collect();
    assert!(out.first().is_some_and(|p| p.is_keyframe));
}

#[test]
fn flush_returns_every_frame_and_encoder_keeps_working() {
    let mut enc = Encoder::new(cfg(1280, 720)).unwrap();
    let dev = enc.device().clone();
    let mut out = Vec::new();
    for i in 0..20 {
        out.extend(enc.encode(&frame(&dev, 1280, 720, i)).unwrap());
    }
    out.extend(enc.flush().unwrap());
    assert_eq!(
        out.len(),
        20,
        "every submitted frame comes back after flush"
    );
    assert!(
        enc.flush().unwrap().is_empty(),
        "second flush has nothing left"
    );
    let mut more = Vec::new();
    for i in 20..25 {
        more.extend(enc.encode(&frame(&dev, 1280, 720, i)).unwrap());
    }
    more.extend(enc.flush().unwrap());
    assert_eq!(more.len(), 5, "encoder accepts frames after a flush");
    assert!(out
        .iter()
        .chain(&more)
        .map(|p| p.pts)
        .collect::<Vec<_>>()
        .windows(2)
        .all(|w| w[0] < w[1]));
}
