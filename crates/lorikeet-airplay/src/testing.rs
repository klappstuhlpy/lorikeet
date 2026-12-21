// SPDX-License-Identifier: GPL-3.0-or-later
//! Fake AirPlay receiver on 127.0.0.1 for integration tests (feature `testing`).
//!
//! It speaks the receiver side of what [`Session`](crate::Session) needs: HAP pair-verify with
//! its own accessory key, encrypted control, `/fp-setup` (a well-formed m2 and an m4 echoing
//! m3; no real FairPlay), SETUP for session / screen audio / video, RECORD, `/feedback`,
//! TEARDOWN, the event channel and the timing port. It decrypts what it receives with the keys
//! the sender announced, so wrong key derivation shows up as `decrypted_frames == 0`.
//! PIN pair-setup is not implemented: `/pair-setup` always answers HAP error 1 (unavailable),
//! which is enough to exercise the sender's HKP 5 -> 3 fallback and "nothing saved on error".
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use aes::cipher::StreamCipher as _;
use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::ChaCha20Poly1305;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier};
use hkdf::Hkdf;
use lorikeet_wire::{decode_response, plist_from_bytes, plist_to_bytes, tlv8_decode, tlv8_encode};
use plist::{Dictionary, Value};
use rand::RngCore;
use sha2::Sha512;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use x25519_dalek::{PublicKey, StaticSecret};

use crate::control::{decode_request, read_message, write_message, Hap, InRequest};
use crate::keys::{
    data_stream_key, event_keys, video_aes_key_iv, CORE_UTILS_MASK, FEATURE_FAIRPLAY,
    FEATURE_STREAM_CONNECTIONS,
};
use crate::mirror_packet::{avcc_is_keyframe, new_ctr, Ctr, HEADER_LEN};
use crate::timing::{boot_now, NTP_EPOCH_OFFSET};
use crate::{Credentials, Receiver};

const ACCESSORY_ID: &str = "FA:KE:00:00:00:01";

#[derive(Debug, Clone, Copy)]
pub struct FakeOptions {
    /// Advertise CoreUtils pairing (ChaCha media, RECORD before media SETUP) like a tvOS 17+
    /// Apple TV; `false` behaves like an older receiver (AES-CTR video, no screen audio).
    pub core_utils: bool,
    /// Answer every SETUP with 403 (a receiver refusing the session).
    pub reject_setup: bool,
    /// HAP error code `/pair-setup` answers with (1 = unavailable: the sender retries HKP 3).
    pub pair_setup_error: u8,
    /// Hold the reply to the video SETUP this long (a slow receiver, for cancel tests).
    pub video_setup_delay: Duration,
}

impl Default for FakeOptions {
    fn default() -> Self {
        Self {
            core_utils: true,
            reject_setup: false,
            pair_setup_error: 1,
            video_setup_delay: Duration::ZERO,
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct FakeStats {
    /// Control requests in arrival order, e.g. `POST /pair-verify hkp=5 pd=1`, `POST /fp-setup`,
    /// `SETUP session`, `SETUP audio`, `SETUP video`, `RECORD`, `POST /feedback`, `TEARDOWN`.
    pub log: Vec<String>,
    pub codec_configs: usize,
    pub video_frames: usize,
    pub keyframes: usize,
    pub heartbeats: usize,
    /// Video payloads that decrypted with the announced keys and parsed as AVCC.
    pub decrypted_frames: usize,
    /// Audio RTP packets that authenticated with the announced `shk`.
    pub audio_packets: usize,
    pub sync_packets: usize,
    /// How far in the future each video frame / audio packet was due when it arrived, in ms,
    /// by the sender's clock (sender and fake share a process). Negative: too late.
    pub video_leads_ms: Vec<f64>,
    pub audio_leads_ms: Vec<f64>,
    /// `latencyMs` of the video SETUP.
    pub video_latency_ms: u64,
    /// Valid answers from the sender's timing port to our timing request.
    pub timing_replies: usize,
    /// 200 answers from the sender on the event channel.
    pub event_replies: usize,
    /// The `timingPort` the sender advertised in its session SETUP.
    pub sender_timing_port: u16,
}

#[derive(Default)]
struct Keys {
    shared: Option<[u8; 32]>,
    video_id: u64,
    shk: Option<[u8; 16]>,
    audio_key: Option<[u8; 32]>,
    /// Last time announce: this RTP time plays at this NTP time.
    audio_sync: Option<(u32, u64)>,
}

/// `ts` (32.32 seconds on the boot clock) relative to now.
fn lead_ms(ts: u64) -> f64 {
    ts as f64 / 4_294_967.296 - boot_now().as_secs_f64() * 1000.0
}

struct Shared {
    stats: StdMutex<FakeStats>,
    keys: StdMutex<Keys>,
    close: watch::Sender<bool>,
    accessory: SigningKey,
    controller_ltpk: [u8; 32],
    core_utils: bool,
    opts: FakeOptions,
    ports: Ports,
    timing: UdpSocket,
}

#[derive(Clone, Copy)]
struct Ports {
    data: u16,
    event: u16,
    timing: u16,
    audio_data: u16,
    audio_ctl: u16,
}

impl Shared {
    fn stat(&self, f: impl FnOnce(&mut FakeStats)) {
        f(&mut self.stats.lock().unwrap());
    }

    async fn closed(&self) {
        let _ = self.close.subscribe().wait_for(|c| *c).await;
    }
}

pub struct FakeReceiver {
    /// What discovery would report for this receiver (127.0.0.1, its control port).
    pub receiver: Receiver,
    /// Credentials this receiver accepts in pair-verify.
    pub credentials: Credentials,
    shared: Arc<Shared>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for FakeReceiver {
    fn drop(&mut self) {
        let _ = self.shared.close.send(true);
        self.tasks.iter().for_each(JoinHandle::abort);
    }
}

fn rand32() -> [u8; 32] {
    let mut b = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b
}

const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

impl FakeReceiver {
    pub async fn start(opts: FakeOptions) -> FakeReceiver {
        let tcp = || async { TcpListener::bind((LOCAL, 0)).await.expect("bind TCP") };
        let udp = || async { UdpSocket::bind((LOCAL, 0)).await.expect("bind UDP") };
        let (control, data, event) = (tcp().await, tcp().await, tcp().await);
        let (timing, audio_data, audio_ctl) = (udp().await, udp().await, udp().await);
        let port = |a: std::io::Result<SocketAddr>| a.expect("local addr").port();
        let ports = Ports {
            data: port(data.local_addr()),
            event: port(event.local_addr()),
            timing: port(timing.local_addr()),
            audio_data: port(audio_data.local_addr()),
            audio_ctl: port(audio_ctl.local_addr()),
        };
        let accessory = SigningKey::from_bytes(&rand32());
        let controller = SigningKey::from_bytes(&rand32());
        let credentials = Credentials {
            receiver_id: "fake-receiver".into(),
            accessory_id: ACCESSORY_ID.into(),
            controller_id: "lorikeet-test-controller".into(),
            ltsk: controller.to_bytes(),
            ltpk: controller.verifying_key().to_bytes(),
            peer_ltpk: accessory.verifying_key().to_bytes(),
        };
        let core = if opts.core_utils { CORE_UTILS_MASK } else { 0 };
        let receiver = Receiver {
            id: "fake-receiver".into(),
            name: "Fake Apple TV".into(),
            model: "AppleTV14,1".into(),
            addrs: vec![LOCAL],
            port: port(control.local_addr()),
            features: FEATURE_FAIRPLAY | FEATURE_STREAM_CONNECTIONS | core,
            requires_pin: true,
        };
        let shared = Arc::new(Shared {
            stats: StdMutex::default(),
            keys: StdMutex::default(),
            close: watch::channel(false).0,
            accessory,
            controller_ltpk: credentials.ltpk,
            core_utils: opts.core_utils,
            opts,
            ports,
            timing,
        });
        let tasks = vec![
            accept(control, shared.clone(), |s, io| {
                Box::pin(serve_control(s, io))
            }),
            accept(data, shared.clone(), |s, io| Box::pin(serve_data(s, io))),
            accept(event, shared.clone(), |s, io| Box::pin(serve_event(s, io))),
            tokio::spawn(serve_audio(shared.clone(), audio_data, false)),
            tokio::spawn(serve_audio(shared.clone(), audio_ctl, true)),
        ];
        FakeReceiver {
            receiver,
            credentials,
            shared,
            tasks,
        }
    }

    pub fn stats(&self) -> FakeStats {
        self.shared.stats.lock().unwrap().clone()
    }

    /// Polls until `f` holds or `timeout` passes; returns whether it held.
    pub async fn wait_until(&self, f: impl Fn(&FakeStats) -> bool, timeout: Duration) -> bool {
        let end = tokio::time::Instant::now() + timeout;
        while tokio::time::Instant::now() < end {
            if f(&self.stats()) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        f(&self.stats())
    }

    /// Simulates the receiver going away: every connection is closed, nothing more is accepted.
    pub fn disconnect(&self) {
        let _ = self.shared.close.send(true);
    }
}

type Serve =
    fn(Arc<Shared>, TcpStream) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

fn accept(l: TcpListener, s: Arc<Shared>, serve: Serve) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let conn = tokio::select! {
                c = l.accept() => c,
                _ = s.closed() => return,
            };
            let Ok((io, _)) = conn else { return };
            let s2 = s.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = serve(s2.clone(), io) => {}
                    _ = s2.closed() => {}
                }
            });
        }
    })
}

fn hkdf32(ikm: &[u8], salt: &str, info: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    Hkdf::<Sha512>::new(Some(salt.as_bytes()), ikm)
        .expand(info.as_bytes(), &mut out)
        .unwrap();
    out
}

fn label_nonce(label: &[u8; 8]) -> chacha20poly1305::Nonce {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(label);
    n.into()
}

fn reply(req: &InRequest, status: u16, body: &[u8]) -> Vec<u8> {
    let cseq = req.header("CSeq").unwrap_or("0");
    let mut out = format!(
        "RTSP/1.0 {status} X\r\nCSeq: {cseq}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

fn tlv(items: &[(u8, &[u8])]) -> Vec<u8> {
    tlv8_encode(
        &items
            .iter()
            .map(|(t, v)| (*t, v.to_vec()))
            .collect::<Vec<_>>(),
    )
}

fn plist_reply(d: Dictionary) -> Vec<u8> {
    plist_to_bytes(&Value::Dictionary(d)).unwrap()
}

fn uint(v: u16) -> Value {
    Value::Integer(u64::from(v).into())
}

/// Per-connection pair-verify state: (secret, our public key, the sender's public key).
type Verify = Option<([u8; 32], [u8; 32], [u8; 32])>;

async fn serve_control(s: Arc<Shared>, mut io: TcpStream) {
    let (mut hap, mut raw, mut plain): (Option<Hap>, _, _) = (None, Vec::new(), Vec::new());
    let mut verify: Verify = None;
    while let Ok(req) = read_message(&mut io, &mut hap, &mut raw, &mut plain, decode_request).await
    {
        let mut encrypt_after = None;
        let (status, body) = handle(&s, &req, &mut verify, &mut encrypt_after);
        if req.method == "SETUP"
            && s.stats
                .lock()
                .unwrap()
                .log
                .last()
                .is_some_and(|l| l == "SETUP video")
        {
            tokio::time::sleep(s.opts.video_setup_delay).await;
        }
        if write_message(&mut io, &mut hap, &reply(&req, status, &body))
            .await
            .is_err()
        {
            return;
        }
        if let Some(shared) = encrypt_after {
            let (write, read) = lorikeet_pairing::control_keys(&shared);
            hap = Some(Hap::new(&read, &write)); // receiver side: directions swapped
        }
    }
}

fn handle(
    s: &Arc<Shared>,
    req: &InRequest,
    verify: &mut Verify,
    encrypt_after: &mut Option<[u8; 32]>,
) -> (u16, Vec<u8>) {
    let path = req.uri.as_str();
    let log = |e: String| s.stat(|st| st.log.push(e));
    match (req.method.as_str(), path) {
        ("POST", "/pair-verify" | "/pair-setup" | "/pair-pin-start") => {
            let hkp = req.header("X-Apple-HKP").unwrap_or("-");
            let pd = req.header("X-Apple-PD").unwrap_or("-");
            log(format!("POST {path} hkp={hkp} pd={pd}"));
            match path {
                "/pair-pin-start" => (200, Vec::new()),
                "/pair-setup" => (200, tlv(&[(6, &[2]), (7, &[s.opts.pair_setup_error])])),
                _ => (200, pair_verify(s, &req.body, verify, encrypt_after)),
            }
        }
        ("POST", "/fp-setup") => {
            log("POST /fp-setup".into());
            match req.body.len() {
                16 => {
                    let mut m2 = b"FPLY\x03\x01\x02\x00\x00\x00\x00\x82\x02\x00".to_vec();
                    m2.extend_from_slice(&[0x5a; 128]);
                    (200, m2)
                }
                164 => {
                    let mut m4 = b"FPLY\x03\x01\x04\x00\x00\x00\x00\x14".to_vec();
                    m4.extend_from_slice(&req.body[144..]);
                    (200, m4)
                }
                _ => (400, Vec::new()),
            }
        }
        ("SETUP", _) => setup(s, &req.body),
        ("RECORD" | "TEARDOWN" | "GET_PARAMETER" | "SET_PARAMETER", _) | ("POST", "/feedback") => {
            log(format!(
                "{} {}",
                req.method,
                if req.method == "POST" { path } else { "" }
            )
            .trim()
            .to_string());
            (200, Vec::new())
        }
        _ => (404, Vec::new()),
    }
}

fn pair_verify(
    s: &Shared,
    body: &[u8],
    verify: &mut Verify,
    encrypt_after: &mut Option<[u8; 32]>,
) -> Vec<u8> {
    let fail = || tlv(&[(6, &[4]), (7, &[2])]);
    let Ok(items) = tlv8_decode(body) else {
        return fail();
    };
    let find = |t: u8| {
        items
            .iter()
            .find(|(k, _)| *k == t)
            .map(|(_, v)| v.as_slice())
    };
    match find(6) {
        Some([1]) => {
            let Some(Ok(client)) = find(3).map(<[u8; 32]>::try_from) else {
                return fail();
            };
            let secret = rand32();
            let server = PublicKey::from(&StaticSecret::from(secret)).to_bytes();
            let shared = StaticSecret::from(secret)
                .diffie_hellman(&PublicKey::from(client))
                .to_bytes();
            let key = hkdf32(
                &shared,
                "Pair-Verify-Encrypt-Salt",
                "Pair-Verify-Encrypt-Info",
            );
            let sig = s
                .accessory
                .sign(&[&server[..], ACCESSORY_ID.as_bytes(), &client].concat());
            let mut inner = tlv(&[(1, ACCESSORY_ID.as_bytes()), (10, &sig.to_bytes())]);
            let tag = ChaCha20Poly1305::new((&key).into())
                .encrypt_in_place_detached(&label_nonce(b"PV-Msg02"), &[], &mut inner)
                .unwrap();
            inner.extend_from_slice(&tag);
            *verify = Some((shared, server, client));
            tlv(&[(6, &[2]), (3, &server), (5, &inner)])
        }
        Some([3]) => {
            let (Some((shared, server, client)), Some(enc)) = (*verify, find(5)) else {
                return fail();
            };
            let key = hkdf32(
                &shared,
                "Pair-Verify-Encrypt-Salt",
                "Pair-Verify-Encrypt-Info",
            );
            let Some(split) = enc.len().checked_sub(16) else {
                return fail();
            };
            let mut ct = enc[..split].to_vec();
            let cipher = ChaCha20Poly1305::new((&key).into());
            if cipher
                .decrypt_in_place_detached(
                    &label_nonce(b"PV-Msg03"),
                    &[],
                    &mut ct,
                    enc[split..].into(),
                )
                .is_err()
            {
                return fail();
            }
            let Ok(inner) = tlv8_decode(&ct) else {
                return fail();
            };
            let get = |t: u8| {
                inner
                    .iter()
                    .find(|(k, _)| *k == t)
                    .map(|(_, v)| v.as_slice())
            };
            let (Some(id), Some(Ok(sig))) = (get(1), get(10).map(<[u8; 64]>::try_from)) else {
                return fail();
            };
            let ok = ed25519_dalek::VerifyingKey::from_bytes(&s.controller_ltpk).is_ok_and(|k| {
                k.verify(
                    &[&client[..], id, &server].concat(),
                    &Signature::from_bytes(&sig),
                )
                .is_ok()
            });
            if !ok {
                return fail();
            }
            s.keys.lock().unwrap().shared = Some(shared);
            *encrypt_after = Some(shared);
            tlv(&[(6, &[4])])
        }
        _ => fail(),
    }
}

fn setup(s: &Arc<Shared>, body: &[u8]) -> (u16, Vec<u8>) {
    let Ok(Value::Dictionary(d)) = plist_from_bytes(body) else {
        return (400, Vec::new());
    };
    if let Some(tp) = d
        .get("timingPort")
        .and_then(Value::as_unsigned_integer)
        .and_then(|v| u16::try_from(v).ok())
    {
        s.stat(|st| st.sender_timing_port = tp);
    }
    if s.opts.reject_setup {
        return (403, Vec::new());
    }
    let stream = d
        .get("streams")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_dictionary);
    let p = s.ports;
    let mut out = Dictionary::new();
    let mut one = Dictionary::new();
    match stream.map(|st| (st, st.get("type").and_then(Value::as_unsigned_integer))) {
        None => {
            s.stat(|st| st.log.push("SETUP session".into()));
            out.insert("timingPort".into(), uint(p.timing));
            out.insert("eventPort".into(), uint(p.event));
            if let Some(tp) = d
                .get("timingPort")
                .and_then(Value::as_unsigned_integer)
                .and_then(|v| u16::try_from(v).ok())
            {
                probe_timing(s, tp);
            }
            return (200, plist_reply(out));
        }
        Some((st, Some(96))) => {
            s.stat(|x| x.log.push("SETUP audio".into()));
            s.keys.lock().unwrap().audio_key = st
                .get("shk")
                .and_then(Value::as_data)
                .and_then(|k| k.try_into().ok());
            one.insert("type".into(), uint(96));
            one.insert("dataPort".into(), uint(p.audio_data));
            one.insert("controlPort".into(), uint(p.audio_ctl));
        }
        Some((st, Some(110))) => {
            let ms = st.get("latencyMs").and_then(Value::as_unsigned_integer);
            s.stat(|x| {
                x.log.push("SETUP video".into());
                x.video_latency_ms = ms.unwrap_or(0);
            });
            let mut k = s.keys.lock().unwrap();
            k.video_id = st
                .get("streamConnectionID")
                .and_then(Value::as_unsigned_integer)
                .unwrap_or(0);
            k.shk = st
                .get("shk")
                .and_then(Value::as_data)
                .and_then(|v| v.try_into().ok());
            one.insert("type".into(), uint(110));
            one.insert("dataPort".into(), uint(p.data));
        }
        _ => return (400, Vec::new()),
    }
    out.insert("streams".into(), Value::Array(vec![Value::Dictionary(one)]));
    (200, plist_reply(out))
}

/// Measures the sender's clock once, as a receiver does after the session SETUP.
fn probe_timing(s: &Arc<Shared>, port: u16) {
    let s = s.clone();
    tokio::spawn(async move {
        let mut req = [0u8; 32];
        req[..4].copy_from_slice(&[0x80, 0xd2, 0, 1]);
        req[24..32].copy_from_slice(&0x0102_0304_0506_0708u64.to_be_bytes());
        if s.timing
            .send_to(&req, SocketAddr::new(LOCAL, port))
            .await
            .is_err()
        {
            return;
        }
        let mut buf = [0u8; 64];
        let answer = async {
            loop {
                // The sender also probes this port with requests (0xd2); skip those.
                match s.timing.recv_from(&mut buf).await {
                    Ok((32, _)) if buf[1] == 0xd3 && buf[8..16] == req[24..32] => return,
                    _ => {}
                }
            }
        };
        if tokio::time::timeout(Duration::from_secs(2), answer)
            .await
            .is_ok()
        {
            s.stat(|st| st.timing_replies += 1);
        }
    });
}

async fn serve_data(s: Arc<Shared>, mut io: TcpStream) {
    let mut ctr: Option<Ctr> = None;
    let mut counter = 0u64;
    let mut hdr = [0u8; HEADER_LEN];
    while io.read_exact(&mut hdr).await.is_ok() {
        let size = u32::from_le_bytes(hdr[..4].try_into().unwrap()) as usize;
        if size > 16 * 1024 * 1024 + 16 {
            return;
        }
        let mut payload = vec![0u8; size];
        if io.read_exact(&mut payload).await.is_err() {
            return;
        }
        match hdr[4] {
            1 => s.stat(|st| st.codec_configs += 1),
            2 => s.stat(|st| st.heartbeats += 1),
            0 => {
                let keyframe = hdr[5] == 0x10;
                let lead = lead_ms(u64::from_le_bytes(hdr[8..16].try_into().unwrap()));
                let (shared, id, shk) = {
                    let k = s.keys.lock().unwrap();
                    (k.shared, k.video_id, k.shk)
                };
                let plain = if s.core_utils {
                    let key = data_stream_key(&shared.unwrap_or_default(), id);
                    let mut nonce = [0u8; 12];
                    nonce[4..].copy_from_slice(&counter.to_le_bytes());
                    counter += 1;
                    let split = size.saturating_sub(16);
                    let (ct, tag) = payload.split_at(split);
                    let mut ct = ct.to_vec();
                    ChaCha20Poly1305::new((&key).into())
                        .decrypt_in_place_detached(&nonce.into(), &hdr, &mut ct, tag.into())
                        .ok()
                        .map(|_| ct)
                } else {
                    let c = ctr.get_or_insert_with(|| {
                        let (k, iv) = video_aes_key_iv(&shk.unwrap_or_default(), id);
                        new_ctr(&k, &iv)
                    });
                    c.apply_keystream(&mut payload);
                    Some(payload)
                };
                let valid = plain.and_then(|p| avcc_is_keyframe(&p)) == Some(keyframe);
                s.stat(|st| {
                    st.video_frames += 1;
                    st.video_leads_ms.push(lead);
                    st.keyframes += usize::from(keyframe);
                    st.decrypted_frames += usize::from(valid);
                });
            }
            _ => return,
        }
    }
}

async fn serve_event(s: Arc<Shared>, mut io: TcpStream) {
    let shared = s.keys.lock().unwrap().shared.unwrap_or_default();
    let (ew, er) = event_keys(&shared);
    let mut hap = Some(Hap::new(&ew, &er)); // receiver writes with the Events-Write key
    let req = b"POST /command RTSP/1.0\r\nCSeq: 1\r\nContent-Length: 0\r\n\r\n";
    if write_message(&mut io, &mut hap, req).await.is_err() {
        return;
    }
    let (mut raw, mut plain) = (Vec::new(), Vec::new());
    if let Ok(r) = read_message(&mut io, &mut hap, &mut raw, &mut plain, decode_response).await {
        if r.status == 200 {
            s.stat(|st| st.event_replies += 1);
        }
    }
    s.closed().await;
}

async fn serve_audio(s: Arc<Shared>, sock: UdpSocket, control: bool) {
    let mut buf = [0u8; 2048];
    loop {
        let n = tokio::select! {
            r = sock.recv_from(&mut buf) => match r { Ok((n, _)) => n, Err(_) => continue },
            _ = s.closed() => return,
        };
        let p = &buf[..n];
        if control {
            if n == 20 && p[1] == 0xd4 {
                s.keys.lock().unwrap().audio_sync = Some((
                    u32::from_be_bytes(p[4..8].try_into().unwrap()),
                    u64::from_be_bytes(p[8..16].try_into().unwrap()),
                ));
                s.stat(|st| st.sync_packets += 1);
            }
            continue;
        }
        let (Some(key), sync) = ({
            let k = s.keys.lock().unwrap();
            (k.audio_key, k.audio_sync)
        }) else {
            continue;
        };
        if n < 12 + 16 + 8 {
            continue;
        }
        let (body, nonce8) = p[12..].split_at(n - 12 - 8);
        let (ct, tag) = body.split_at(body.len() - 16);
        let mut nonce = [0u8; 12];
        nonce[4..].copy_from_slice(nonce8);
        let mut ct = ct.to_vec();
        if ChaCha20Poly1305::new((&key).into())
            .decrypt_in_place_detached(&nonce.into(), &p[4..12], &mut ct, tag.into())
            .is_ok()
        {
            let lead = sync.map(|(rtp, ntp)| {
                let ahead = u32::from_be_bytes(p[4..8].try_into().unwrap()).wrapping_sub(rtp);
                let ntp = ntp.wrapping_sub(NTP_EPOCH_OFFSET << 32);
                lead_ms(ntp) + f64::from(ahead as i32) / 44.1
            });
            s.stat(|st| {
                st.audio_packets += 1;
                st.audio_leads_ms.extend(lead);
            });
        }
    }
}
