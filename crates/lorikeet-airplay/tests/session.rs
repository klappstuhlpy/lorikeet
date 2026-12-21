// SPDX-License-Identifier: GPL-3.0-or-later
//! Session against the fake receiver (feature `testing`); no real device involved.
#![cfg(feature = "testing")]
use std::sync::Mutex;
use std::time::{Duration, Instant};

use lorikeet_airplay::testing::{FakeOptions, FakeReceiver};
use lorikeet_airplay::{
    pair, AirPlayError, CredentialStore, Credentials, PairError, Session, VideoParams,
    AUDIO_LATENCY_MS, VIDEO_LATENCY_MS,
};

const V: VideoParams = VideoParams {
    width: 1280,
    height: 720,
    fps: 30,
};
const AVCC: [u8; 11] = [1, 0x64, 0, 0x28, 0xff, 0xe1, 0, 1, 0x67, 1, 0x68];
const IDR: [u8; 7] = [0, 0, 0, 3, 0x65, 0x88, 0x84];
const P: [u8; 6] = [0, 0, 0, 2, 0x41, 0x9a];

/// Control requests minus the periodic /feedback.
fn handshake(f: &FakeReceiver) -> Vec<String> {
    f.stats()
        .log
        .into_iter()
        .filter(|l| l != "POST /feedback")
        .collect()
}

#[tokio::test]
async fn connect_runs_pair_verify_fairplay_setup_record_in_order() {
    let f = FakeReceiver::start(FakeOptions::default()).await;
    let mut s = Session::connect(&f.receiver, &f.credentials, V)
        .await
        .unwrap();
    assert_eq!(
        handshake(&f),
        [
            "POST /pair-verify hkp=5 pd=1",
            "POST /pair-verify hkp=5 pd=1",
            "POST /fp-setup",
            "POST /fp-setup",
            "SETUP session",
            "RECORD",
            "SETUP audio",
            "SETUP video",
        ]
    );
    let t = Instant::now();
    s.send_codec_config(&AVCC, t).await.unwrap();
    s.send_video(&IDR, t).await.unwrap();
    s.send_video(&P, t + Duration::from_millis(33))
        .await
        .unwrap();
    for i in 0..3u64 {
        s.send_audio(&[0x20; 100], t + Duration::from_micros(i * 7982))
            .await
            .unwrap();
    }
    let ok = f
        .wait_until(
            |st| {
                st.codec_configs == 1
                    && st.decrypted_frames == 2
                    && st.keyframes == 1
                    && st.audio_packets == 3
                    && st.sync_packets >= 1
                    && st.timing_replies == 1
                    && st.event_replies == 1
                    && st.heartbeats >= 1
                    && st.log.iter().any(|l| l == "POST /feedback")
            },
            Duration::from_secs(4),
        )
        .await;
    assert!(ok, "{:?}", f.stats());
    s.teardown().await.unwrap();
    assert_eq!(f.stats().log.last().map(String::as_str), Some("TEARDOWN"));
}

#[tokio::test]
async fn legacy_receiver_gets_aes_ctr_video_and_late_record() {
    let f = FakeReceiver::start(FakeOptions {
        core_utils: false,
        ..FakeOptions::default()
    })
    .await;
    let mut s = Session::connect(&f.receiver, &f.credentials, V)
        .await
        .unwrap();
    assert_eq!(
        handshake(&f)[4..],
        ["SETUP session", "SETUP audio", "SETUP video", "RECORD"]
    );
    s.send_codec_config(&AVCC, Instant::now()).await.unwrap();
    s.send_video(&IDR, Instant::now()).await.unwrap();
    s.send_video(&P, Instant::now()).await.unwrap();
    assert!(
        f.wait_until(|st| st.decrypted_frames == 2, Duration::from_secs(2))
            .await,
        "{:?}",
        f.stats()
    );
    assert!(matches!(
        s.send_audio(&[0; 10], Instant::now()).await,
        Err(AirPlayError::Unsupported(_))
    ));
}

#[tokio::test]
async fn receiver_dropping_ends_session_within_5s() {
    let f = FakeReceiver::start(FakeOptions::default()).await;
    let mut s = Session::connect(&f.receiver, &f.credentials, V)
        .await
        .unwrap();
    s.send_codec_config(&AVCC, Instant::now()).await.unwrap();
    s.send_video(&IDR, Instant::now()).await.unwrap();
    let t = Instant::now();
    f.disconnect();
    let why = tokio::time::timeout(Duration::from_secs(5), s.closed())
        .await
        .expect("closed() within 5 s");
    assert!(matches!(why, AirPlayError::Disconnected(_)), "{why:?}");
    assert!(t.elapsed() < Duration::from_secs(5));
    assert!(s.send_video(&P, Instant::now()).await.is_err());
}

/// Both streams are stamped with capture time + their latency on one clock, however long the
/// session took to set up and whatever was sent first.
#[tokio::test]
async fn timestamps_are_capture_time_plus_latency_on_one_clock() {
    let f = FakeReceiver::start(FakeOptions::default()).await;
    let old = Instant::now();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut s = Session::connect(&f.receiver, &f.credentials, V)
        .await
        .unwrap();
    assert_eq!(f.stats().video_latency_ms, VIDEO_LATENCY_MS.into());
    s.send_codec_config(&AVCC, old).await.unwrap();
    s.send_video(&IDR, old).await.unwrap(); // stale: due in the past
    s.send_video(&P, Instant::now()).await.unwrap();
    s.send_audio(&[0x20; 100], Instant::now()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await; // time announce is in
    s.send_audio(&[0x20; 100], Instant::now()).await.unwrap();
    let ok = f
        .wait_until(
            |st| st.video_frames == 2 && st.audio_packets == 2,
            Duration::from_secs(2),
        )
        .await;
    let st = f.stats();
    assert!(ok, "{st:?}");
    let near = |lead: f64, ms: u32| (f64::from(ms) - 60.0..=f64::from(ms) + 1.0).contains(&lead);
    assert!(st.video_leads_ms[0] < 0.0, "{st:?}");
    assert!(near(st.video_leads_ms[1], VIDEO_LATENCY_MS), "{st:?}");
    let audio = *st.audio_leads_ms.last().unwrap();
    assert!(near(audio, AUDIO_LATENCY_MS), "{st:?}");
}

#[tokio::test]
async fn wrong_receiver_key_is_rejected() {
    let f = FakeReceiver::start(FakeOptions::default()).await;
    let mut c: Credentials = f.credentials.clone();
    c.peer_ltpk = lorikeet_test_key();
    let e = Session::connect(&f.receiver, &c, V).await.err().unwrap();
    assert!(
        matches!(e, AirPlayError::Pairing(PairError::Unauthenticated(_))),
        "{e:?}"
    );
}

fn lorikeet_test_key() -> [u8; 32] {
    // A valid Ed25519 public key that is not the fake's accessory key.
    let mut k = [0u8; 32];
    k[0] = 1; // y = 1: the identity point encoding, accepted by from_bytes
    k
}

#[derive(Default)]
struct MemStore(Mutex<Vec<String>>);

impl CredentialStore for MemStore {
    fn load(&self, _: &str) -> Option<Credentials> {
        None
    }
    fn save(&self, c: &Credentials) {
        self.0.lock().unwrap().push(c.receiver_id.clone());
    }
    fn forget(&self, _: &str) {}
}

#[tokio::test]
async fn pairing_retries_with_hkp3_and_saves_nothing_on_failure() {
    let f = FakeReceiver::start(FakeOptions::default()).await;
    let store = MemStore::default();
    let mut asked = 0;
    let e = pair(
        &f.receiver,
        "lorikeet-test-controller",
        || {
            asked += 1;
            async { Some("1234".to_string()) }
        },
        &store,
    )
    .await
    .unwrap_err();
    assert_eq!(e, AirPlayError::Pairing(PairError::Rejected(1)));
    assert_eq!(asked, 2);
    let hkps: Vec<String> = f
        .stats()
        .log
        .into_iter()
        .filter(|l| l.contains("/pair-setup"))
        .collect();
    assert_eq!(
        hkps,
        ["POST /pair-setup hkp=5 pd=-", "POST /pair-setup hkp=3 pd=-"]
    );
    assert!(store.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn failed_connect_stops_the_timing_responder() {
    let f = FakeReceiver::start(FakeOptions {
        reject_setup: true,
        ..FakeOptions::default()
    })
    .await;
    let e = Session::connect(&f.receiver, &f.credentials, V)
        .await
        .err()
        .unwrap();
    assert!(
        matches!(e, AirPlayError::Status { status: 403, .. }),
        "{e:?}"
    );
    let port = f.stats().sender_timing_port;
    assert_ne!(port, 0);
    tokio::time::sleep(Duration::from_millis(100)).await; // let the aborts land
    let probe = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut req = [0u8; 32];
    req[..2].copy_from_slice(&[0x80, 0xd2]);
    let _ = probe.send_to(&req, ("127.0.0.1", port)).await;
    let mut buf = [0u8; 64];
    let answer = tokio::time::timeout(Duration::from_millis(300), probe.recv_from(&mut buf)).await;
    assert!(
        !matches!(answer, Ok(Ok(_))),
        "timing responder still answering after a failed connect"
    );
}

#[tokio::test]
async fn final_pairing_errors_do_not_ask_for_a_second_pin() {
    for code in [4u8, 5, 7] {
        let f = FakeReceiver::start(FakeOptions {
            pair_setup_error: code,
            ..FakeOptions::default()
        })
        .await;
        let store = MemStore::default();
        let mut asked = 0;
        let e = pair(
            &f.receiver,
            "c",
            || {
                asked += 1;
                async { Some("1234".to_string()) }
            },
            &store,
        )
        .await
        .unwrap_err();
        assert_eq!(e, AirPlayError::Pairing(PairError::Rejected(code)));
        assert_eq!(asked, 1, "code {code}");
        assert!(store.0.lock().unwrap().is_empty());
    }
}
