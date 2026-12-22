//! Streams a moving test pattern into a running receiver, encoded by this PC's GPU:
//! `cargo run -p lorikeet-receiver --example fake_iphone -- <port>`
//! For checking the viewer window without an iPhone.
#[path = "../tests/common/mod.rs"]
mod common;

use std::time::Duration;

use lorikeet_airplay::{encode_mirror_packet, PacketKind};
use lorikeet_capture::Frame;
use lorikeet_encode::{Encoder, EncoderConfig};
use tokio::io::AsyncWriteExt;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

const W: u32 = 720;
const H: u32 = 1280;

/// A gradient with a white bar that moves down, portrait like a phone.
fn frame(dev: &ID3D11Device, i: u32) -> Frame {
    let mut px = vec![0u8; (W * H * 4) as usize];
    for (n, p) in px.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (n as u32 % W, n as u32 / W);
        let bar = (y + H - (i * 16) % H) % H < 80;
        *p = if bar {
            [255; 4]
        } else {
            [(x / 3) as u8, (y / 6) as u8, 90, 255]
        };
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
    // SAFETY: `init` points at W*H*4 bytes that outlive the call.
    unsafe { dev.CreateTexture2D(&desc, Some(&init), Some(&mut tex)) }.expect("texture");
    Frame {
        texture: tex.expect("texture"),
        width: W,
        height: H,
        pts: Duration::from_secs(1000) + Duration::from_secs(1) * i / 30,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let port = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .expect("usage: fake_iphone <port> (see `lorikeet list`)");
    let mut encoder = Encoder::new(EncoderConfig {
        width: W,
        height: H,
        fps: 30,
        bitrate_kbps: 6000,
    })
    .expect("encoder");
    let device = encoder.device().clone();
    let mut p = common::phone(port).await;
    let (mut data, mut cipher) = common::start_mirroring(&mut p, "Test iPhone").await;
    let (mut configured, mut sent) = (false, 0);
    for i in 0..600 {
        for e in encoder.encode(&frame(&device, i)).expect("encode") {
            if !configured {
                let kind = PacketKind::CodecConfig {
                    width: W,
                    height: H,
                };
                let avcc = encoder.avcc_config();
                let packet = encode_mirror_packet(kind, 0, &avcc, &mut cipher);
                data.write_all(&packet).await.expect("write");
                configured = true;
            }
            let kind = PacketKind::Video {
                keyframe: e.is_keyframe,
            };
            let packet = encode_mirror_packet(kind, 0, &e.nals_avcc, &mut cipher);
            if data.write_all(&packet).await.is_err() {
                println!("receiver closed after {sent} frames");
                return;
            }
            sent += 1;
        }
        tokio::time::sleep(Duration::from_millis(33)).await;
    }
    println!("sent {sent} frames");
    p.request("TEARDOWN", "rtsp://x/1", b"").await;
}
