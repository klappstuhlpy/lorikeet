//! It shows the two halves agree, not that iOS does.
mod common;

use std::time::Duration;

use common::*;
use lorikeet_airplay::{encode_mirror_packet, PacketKind};
use lorikeet_fairplay as fp;
use lorikeet_receiver::{serve, Event, Identity};
use plist::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use tokio::sync::mpsc;

async fn next(events: &mut mpsc::UnboundedReceiver<Event>) -> Event {
    tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("no event")
        .unwrap()
}

async fn start() -> (
    u16,
    mpsc::UnboundedReceiver<Event>,
    lorikeet_receiver::Server,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, events) = mpsc::unbounded_channel();
    let server = serve(listener, Identity::new("Test PC", [3; 32]), move |e| {
        let _ = tx.send(e);
    });
    (port, events, server)
}

#[tokio::test]
async fn mirrors_video_end_to_end() {
    let (port, mut events, server) = start().await;
    let mut p = phone(port).await;
    let (s, info) = p.request("GET", "/info", b"").await;
    assert_eq!(s, 200);
    assert_eq!(parse(&info)["name"].as_string(), Some("Test PC"));

    let (mut data, mut cipher) = start_mirroring(&mut p, "Testphone").await;
    assert_eq!(
        next(&mut events).await,
        Event::Connected("Testphone".into())
    );

    let avcc = vec![1, 0x64, 0, 0x28, 0xff, 0xe0, 0];
    let config = PacketKind::CodecConfig {
        width: 1170,
        height: 2532,
    };
    let frames: [&[u8]; 2] = [&[0, 0, 0, 3, 0x65, 1, 2], &[0, 0, 0, 2, 0x41, 3]];
    let mut wire = encode_mirror_packet(config, 0, &avcc, &mut cipher);
    for (i, f) in frames.iter().enumerate() {
        let kind = PacketKind::Video { keyframe: i == 0 };
        wire.extend(encode_mirror_packet(kind, 0, f, &mut cipher));
    }
    data.write_all(&wire).await.unwrap();
    assert_eq!(next(&mut events).await, Event::Config(avcc));
    for (i, f) in frames.iter().enumerate() {
        let want = Event::Frame {
            keyframe: i == 0,
            data: f.to_vec(),
        };
        assert_eq!(next(&mut events).await, want);
    }

    server.disconnect();
    assert_eq!(next(&mut events).await, Event::Disconnected);
}

async fn first_setup(p: &mut Phone) -> u16 {
    pair(p).await;
    let (mut fps, m1) = fp::fp_setup_phase1();
    let (_, m2) = p.request("POST", "/fp-setup", &m1).await;
    let m3 = fp::fp_setup_phase2(&mut fps, &m2).unwrap();
    p.request("POST", "/fp-setup", &m3).await;
    let ekey = fp::encrypt_stream_key(&fps, &[7; 16]).unwrap();
    let body = dict(vec![("ekey", Value::Data(ekey.to_vec()))]);
    p.request("SETUP", "rtsp://x/1", &body).await.0
}

#[tokio::test]
async fn a_second_phone_is_turned_away_until_the_first_leaves() {
    let (port, _events, _server) = start().await;
    let mut first = phone(port).await;
    assert_eq!(first_setup(&mut first).await, 200);
    let mut second = phone(port).await;
    assert_eq!(first_setup(&mut second).await, 453);
    first.request("TEARDOWN", "rtsp://x/1", b"").await;
    for _ in 0..50 {
        if first_setup(&mut phone(port).await).await == 200 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the slot was never freed");
}

#[tokio::test]
async fn setup_needs_pairing() {
    let (port, _events, _server) = start().await;
    let body = dict(vec![("ekey", Value::Data(vec![0; 72]))]);
    let mut p = phone(port).await;
    assert_eq!(p.request("SETUP", "rtsp://x/1", &body).await.0, 403);
}

#[tokio::test]
async fn garbage_closes_the_connection_without_harm() {
    let (port, _events, _server) = start().await;
    for bad in [
        &b"\x00\x01\x02\r\n\r\n"[..],
        b"POST /x RTSP/1.0\r\nContent-Length: 999999999\r\n\r\n",
    ] {
        let mut t = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        t.write_all(bad).await.unwrap();
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), t.read_to_end(&mut out))
            .await
            .expect("connection left open");
    }
    assert_eq!(phone(port).await.request("OPTIONS", "*", b"").await.0, 200);
}

/// Each SETUP opens sockets; a sender must not be able to open them without end.
#[tokio::test]
async fn repeated_setup_is_cut_off() {
    let (port, _events, _server) = start().await;
    let mut p = phone(port).await;
    assert_eq!(first_setup(&mut p).await, 200);
    let mut stream = plist::Dictionary::new();
    stream.insert("type".into(), Value::Integer(96.into()));
    let body = dict(vec![(
        "streams",
        Value::Array(vec![Value::Dictionary(stream)]),
    )]);
    for _ in 0..20 {
        if p.request("SETUP", "rtsp://x/1", &body).await.0 != 200 {
            return;
        }
    }
    panic!("no limit");
}

#[tokio::test]
async fn only_the_mirroring_phone_sets_the_volume() {
    let (port, mut events, _server) = start().await;
    let mut owner = phone(port).await;
    let _data = start_mirroring(&mut owner, "Owner").await;

    let mut stranger = phone(port).await;
    let (s, _) = stranger
        .request("SET_PARAMETER", "rtsp://x", b"volume: -144\r\n")
        .await;
    assert_eq!(s, 200);
    owner
        .request("SET_PARAMETER", "rtsp://x", b"volume: -20\r\n")
        .await;
    loop {
        if let Event::Volume(gain) = next(&mut events).await {
            assert!((gain - 0.1).abs() < 1e-6, "{gain}");
            break;
        }
    }
}
