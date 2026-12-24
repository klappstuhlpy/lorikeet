// SPDX-License-Identifier: GPL-3.0-or-later
//! Mirroring session: pair-verify, FairPlay, SETUP (control, screen audio, video), RECORD,
//! then the video data channel, heartbeat, `/feedback` keep-alive and screen-audio RTP.
//!
//! Flow and SETUP dictionaries follow research/doubletake mirror.go
//! (`setupMirrorSessionAttempt`) and research/rustplay crates/tx/src/session/mirror_flow.rs:
//!   1. TCP to the receiver, pair-verify (X-Apple-HKP 5, falling back to 3; X-Apple-PD 1),
//!      then HAP-encrypted control.
//!   2. FairPlay SAP over the encrypted channel when feature 14 is advertised (doubletake runs
//!      pair-verify first, then `/fp-setup`).
//!   3. Control SETUP (session keys only, timing = NTP). A 400/405/406/415/455/501 switches
//!      once to the legacy media-first order.
//!   4. RECORD before the media SETUPs on CoreUtils receivers, after them otherwise.
//!   5. Screen-audio SETUP (type 96, ALAC 44.1 kHz, 352 spf, ChaCha `shk`), then video SETUP
//!      (type 110) and a TCP connection to its `dataPort`.
//!
//! CoreUtils receivers (all tvOS 17+ Apple TVs) encrypt video with ChaCha20-Poly1305 keyed
//! from the pair-verify secret; others with the legacy AES-CTR stream keyed from `shk`.
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::ChaCha20Poly1305;
use lorikeet_fairplay::{
    derive_stream_master_key, encrypt_stream_key, fp_confirm_m4, fp_setup_phase1, fp_setup_phase2,
};
use lorikeet_pairing::{
    pair_pin_start, pair_setup_pin, pair_verify, CredentialStore, Credentials, PairError,
    SessionKeys, HKP_LEGACY, HKP_SCREEN_CAPTURE,
};
use lorikeet_wire::{plist_from_bytes, plist_to_bytes};
use plist::{Dictionary, Value};
use rand::RngCore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::net::{TcpSocket, TcpStream, UdpSocket};
use tokio::sync::{watch, Mutex};
use tokio::task::JoinHandle;

use crate::control::{
    connect_any, decode_request, ok_reply, read_message, write_message, Control, Hap,
    PairTransport, REQUEST_TIMEOUT,
};
use crate::keys::{
    data_stream_key, event_keys, video_aes_key_iv, CORE_UTILS_MASK, FEATURE_FAIRPLAY,
    FEATURE_STREAM_CONNECTIONS,
};
use crate::mirror_packet::{
    avcc_is_keyframe, encode_mirror_packet, header, new_ctr, ChaChaStream, PacketKind, StreamCipher,
};
use crate::timing::{self, boot_at, compact, ntp_at};
use crate::{AirPlayError, Receiver};

/// Default for `LORIKEET_VIDEO_LATENCY_MS`: a frame is shown this long after it was captured.
/// Capture, encode and network must fit in it. 100 ms is doubletake's Wi-Fi profile (75 ms on
/// a cable, also rustplay's value).
pub const VIDEO_LATENCY_MS: u32 = 100;
/// Default for `LORIKEET_AUDIO_LATENCY_MS`: the screen-audio playout lead iOS announces
/// (7497 samples; rustplay AUDIO_LATENCY_SAMPLES).
pub const AUDIO_LATENCY_MS: u32 = 170;

const BPLIST: &str = "application/x-apple-binary-plist";
const OCTETS: &str = "application/octet-stream";
const SOURCE_VERSION: &str = "980.71.1";
const MAX_VIDEO_PAYLOAD: usize = 16 * 1024 * 1024;
/// RTP header + ALAC + tag + nonce must fit the receiver's 1472-byte datagram buffer.
const MAX_AUDIO_PAYLOAD: usize = 1472 - 12 - 16 - 8;
const DATA_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const HEARTBEAT_EVERY: Duration = Duration::from_secs(1);
/// /feedback every 2 s with a 2 s answer deadline: a receiver that vanishes without closing
/// its sockets (cable pull, standby) is noticed within about 4 s (Review Focus 1).
const FEEDBACK_EVERY: Duration = Duration::from_secs(2);
const FEEDBACK_TIMEOUT: Duration = Duration::from_secs(2);
const TEARDOWN_TIMEOUT: Duration = Duration::from_secs(2);
/// Small on purpose (rustplay and doubletake use the same): on a slow network frames must back
/// up here, where stale ones can be dropped, not in a megabyte-sized kernel buffer.
const VIDEO_SEND_BUFFER: u32 = 64 * 1024;

/// A latency override in ms; anything unparsable means `default`, the rest is clamped.
fn latency_ms(value: Option<&str>, default: u32, min: u32) -> u32 {
    value
        .and_then(|v| v.trim().parse::<u32>().ok())
        .map_or(default, |ms| ms.clamp(min, 2000))
}

/// Playout leads of one session.
#[derive(Clone, Copy)]
struct Latency {
    video: Duration,
    audio_samples: u32,
}

impl Latency {
    fn from_env() -> Self {
        let get =
            |k: &str, default, min| latency_ms(std::env::var(k).ok().as_deref(), default, min);
        let video = get("LORIKEET_VIDEO_LATENCY_MS", VIDEO_LATENCY_MS, 20);
        let audio = get("LORIKEET_AUDIO_LATENCY_MS", AUDIO_LATENCY_MS, 50);
        log::debug!("playout latency: video {video} ms, audio {audio} ms");
        Latency {
            video: Duration::from_millis(video.into()),
            audio_samples: audio * 441 / 10,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoParams {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

type Failure = Arc<watch::Sender<Option<AirPlayError>>>;

fn fail(state: &Failure, e: AirPlayError) {
    log::debug!("session failure: {e}");
    state.send_if_modified(|s| s.is_none() && s.replace(e).is_none());
}

/// Background tasks are aborted when the session goes away.
struct Tasks(Vec<JoinHandle<()>>);

impl Drop for Tasks {
    fn drop(&mut self) {
        self.0.iter().for_each(JoinHandle::abort);
    }
}

struct Audio {
    data: UdpSocket,
    ctl: UdpSocket,
    data_to: SocketAddr,
    ctl_to: SocketAddr,
    aead: ChaCha20Poly1305,
    seq: u16,
    counter: u64,
    rtp0: u32,
    /// Capture time of the first packet, RTP time `rtp0`.
    at0: Option<Instant>,
    last_sync: Option<Instant>,
}

pub struct Session {
    ctl: Arc<Mutex<Control>>,
    uri: String,
    data: Arc<Mutex<OwnedWriteHalf>>,
    cipher: StreamCipher,
    video: VideoParams,
    latency: Latency,
    last_ts: u64,
    video_started: Arc<AtomicBool>,
    audio: Option<Audio>,
    state: Failure,
    _tasks: Tasks,
}

fn rand_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b
}

fn hex_upper(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

fn io_err(e: std::io::Error) -> AirPlayError {
    AirPlayError::Io(e.to_string())
}

/// PIN-pairs with `r` and saves the credentials, but only after a pair-verify with them has
/// succeeded. Tries `X-Apple-HKP: 5` (screen capture) first and HKP 3 if the receiver
/// rejects that pairing type. `pin` is asked once per attempt, after the receiver shows the
/// code; `None` cancels. Nothing is saved on any error.
pub async fn pair<F, Fut>(
    r: &Receiver,
    controller_id: &str,
    mut pin: F,
    store: &impl CredentialStore,
) -> Result<Credentials, AirPlayError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<String>>,
{
    let mut last = AirPlayError::NoAddress;
    for hkp in [HKP_SCREEN_CAPTURE, HKP_LEGACY] {
        let mut ctl = Control::new(connect_any(&r.addrs, r.port).await?);
        let mut t = PairTransport {
            ctl: &mut ctl,
            hkp,
            client_id: controller_id,
        };
        let attempt = async {
            pair_pin_start(&mut t).await?;
            let Some(code) = pin().await else {
                return Err(AirPlayError::Cancelled);
            };
            let c = pair_setup_pin(&mut t, code.trim(), controller_id, &r.id).await?;
            pair_verify(&mut t, &c).await?;
            Ok(c)
        };
        log::debug!("PIN pairing with X-Apple-HKP {hkp}");
        match attempt.await {
            Ok(c) => {
                log::debug!("pair-setup and pair-verify ok (HKP {hkp}); saving credentials");
                store.save(&c);
                return Ok(c);
            }
            Err(AirPlayError::Pairing(e)) if hkp_rejected(&e) => {
                log::debug!("pairing with HKP {hkp} refused: {e}");
                last = e.into()
            }
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

/// The receiver refused this pairing type: an HTTP 4xx, or HAP error 1 (unknown) or 6
/// (unavailable). Wrong PIN, back-off, MaxPeers/MaxTries/Busy, timeouts and 5xx are final, so
/// the user is not asked for a second PIN.
fn hkp_rejected(e: &PairError) -> bool {
    match e {
        PairError::Rejected(c) => matches!(c, 1 | 6),
        PairError::Transport(m) => {
            crate::control::http_status(m).is_some_and(|s| (400..500).contains(&s))
        }
        _ => false,
    }
}

/// A UDP send can report an earlier ICMP port-unreachable (Windows); that is not fatal.
fn ignore_reset(e: std::io::Error) -> Result<usize, AirPlayError> {
    match e.kind() {
        std::io::ErrorKind::ConnectionReset => Ok(0),
        _ => Err(io_err(e)),
    }
}

async fn verified_control(
    r: &Receiver,
    c: &Credentials,
) -> Result<(Control, SessionKeys), AirPlayError> {
    let mut last = AirPlayError::NoAddress;
    for hkp in [HKP_SCREEN_CAPTURE, HKP_LEGACY] {
        let mut ctl = Control::new(connect_any(&r.addrs, r.port).await?);
        log::debug!(
            "control connected to {:?}; pair-verify with X-Apple-HKP {hkp}",
            ctl.peer().ok()
        );
        match pair_verify(
            &mut PairTransport {
                ctl: &mut ctl,
                hkp,
                client_id: &c.controller_id,
            },
            c,
        )
        .await
        {
            Ok(keys) => {
                log::debug!("pair-verify ok (HKP {hkp}); control channel now encrypted");
                ctl.encrypt(&keys.control_write, &keys.control_read);
                return Ok((ctl, keys));
            }
            Err(e) if hkp_rejected(&e) => {
                log::debug!("pair-verify with HKP {hkp} refused: {e}");
                last = e.into()
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(last)
}

struct FairPlay {
    ekey: [u8; 72],
    eiv: [u8; 16],
    key: [u8; 16],
}

/// FairPlay SAP; `None` if the receiver has no `/fp-setup` (404), like doubletake.
async fn fairplay(ctl: &mut Control, shared: &[u8]) -> Result<Option<FairPlay>, AirPlayError> {
    let (mut fp, m1) = fp_setup_phase1();
    let et = [("X-Apple-ET", "32")];
    let r = ctl
        .request("POST", "/fp-setup", &et, Some(OCTETS), m1, REQUEST_TIMEOUT)
        .await?;
    match r.status {
        200 => {}
        404 => {
            log::debug!("receiver has no /fp-setup (404): FairPlay skipped");
            return Ok(None);
        }
        status => {
            return Err(AirPlayError::Status {
                what: "fp-setup m1",
                status,
            })
        }
    }
    let m3 = fp_setup_phase2(&mut fp, &r.body)?;
    log::debug!("FairPlay m2 accepted, sending m3");
    let m4 = ctl
        .call(
            "fp-setup m3",
            "POST",
            "/fp-setup",
            &et,
            Some(OCTETS),
            m3.clone(),
        )
        .await?;
    fp_confirm_m4(&fp, &m3, &m4.body)?;
    log::debug!("FairPlay m4 confirmed");
    let raw: [u8; 16] = rand_bytes();
    let ekey = encrypt_stream_key(&fp, &raw)?;
    // pair-verify sent X-Apple-PD: 1, which asks the receiver to mix in the shared secret.
    Ok(Some(FairPlay {
        ekey,
        eiv: rand_bytes(),
        key: derive_stream_master_key(&raw, Some(shared)),
    }))
}

fn uint(v: u64) -> Value {
    Value::Integer(v.into())
}

fn int_at(d: &Dictionary, k: &str) -> u64 {
    d.get(k).and_then(Value::as_unsigned_integer).unwrap_or(0)
}

fn port_at(d: &Dictionary, k: &str) -> u16 {
    u16::try_from(int_at(d, k)).unwrap_or(0)
}

fn streams(v: Vec<Dictionary>) -> Dictionary {
    let mut d = Dictionary::new();
    d.insert(
        "streams".into(),
        Value::Array(v.into_iter().map(Value::Dictionary).collect()),
    );
    d
}

fn reply_dict(body: &[u8]) -> Result<Dictionary, AirPlayError> {
    if body.is_empty() {
        return Ok(Dictionary::new());
    }
    match plist_from_bytes(body).map_err(|e| AirPlayError::Protocol(e.to_string()))? {
        Value::Dictionary(d) => Ok(d),
        _ => Err(AirPlayError::Protocol(
            "SETUP reply is not a dictionary".into(),
        )),
    }
}

/// First stream of `kind` in a SETUP reply.
fn reply_stream(d: &Dictionary, kind: u64) -> Option<&Dictionary> {
    d.get("streams")?
        .as_array()?
        .iter()
        .filter_map(Value::as_dictionary)
        .find(|s| int_at(s, "type") == kind)
}

/// (data, control) ports of a screen-audio stream; `streamConnections` overrides legacy keys.
fn audio_ports(s: &Dictionary) -> (u16, u16) {
    let conn = |k: &str| {
        s.get("streamConnections")?
            .as_dictionary()?
            .get(k)?
            .as_dictionary()
            .map(|d| port_at(d, "streamConnectionKeyPort"))
            .filter(|p| *p > 0)
    };
    (
        conn("streamConnectionTypeRTP").unwrap_or(port_at(s, "dataPort")),
        conn("streamConnectionTypeRTCP").unwrap_or(port_at(s, "controlPort")),
    )
}

fn audio_stream(
    id: u64,
    control_port: u16,
    shk: Option<&[u8; 32]>,
    stream_connections: bool,
    latency_samples: u32,
) -> Dictionary {
    let mut s = Dictionary::new();
    for (k, v) in [
        ("type", 96),
        ("streamConnectionID", id),
        ("ct", 2),
        ("spf", 352),
        ("sr", 44_100),
        ("audioFormat", 0x40000),
    ] {
        s.insert(k.into(), uint(v));
    }
    s.insert("audioMode".into(), Value::String("default".into()));
    s.insert("usingScreen".into(), Value::Boolean(true));
    s.insert("latencyMin".into(), uint(0));
    s.insert("latencyMax".into(), uint(latency_samples.into()));
    s.insert("redundantAudio".into(), uint(2));
    if let Some(k) = shk {
        s.insert("shk".into(), Value::Data(k.to_vec()));
    }
    if stream_connections {
        s.insert("isMedia".into(), Value::Boolean(false));
        s.insert("supportsDynamicStreamID".into(), Value::Boolean(true));
        let mut rtp = Dictionary::new();
        rtp.insert(
            "streamConnectionKeyUseStreamEncryptionKey".into(),
            Value::Boolean(shk.is_some()),
        );
        let mut rtcp = Dictionary::new();
        rtcp.insert("streamConnectionKeyPort".into(), uint(control_port.into()));
        let mut c = Dictionary::new();
        c.insert("streamConnectionTypeRTP".into(), Value::Dictionary(rtp));
        c.insert("streamConnectionTypeRTCP".into(), Value::Dictionary(rtcp));
        s.insert("streamConnections".into(), Value::Dictionary(c));
    } else {
        s.insert("controlPort".into(), uint(control_port.into()));
    }
    s
}

fn video_stream(id: u64, shk: &[u8; 16], shiv: &[u8; 16], latency: Duration) -> Dictionary {
    let mut s = Dictionary::new();
    s.insert("type".into(), uint(110));
    s.insert("streamConnectionID".into(), uint(id));
    s.insert("latencyMs".into(), uint(latency.as_millis() as u64));
    let names = ["SubSu", "BePxT", "AfPxT", "BefEn", "EmEnc"].map(|n| {
        let mut d = Dictionary::new();
        d.insert("name".into(), Value::String(n.into()));
        Value::Dictionary(d)
    });
    s.insert("timestampInfo".into(), Value::Array(names.to_vec()));
    s.insert("shk".into(), Value::Data(shk.to_vec()));
    s.insert("shiv".into(), Value::Data(shiv.to_vec()));
    s
}

/// 400/405/406/415/455/501 to the control SETUP: the receiver wants media-first order.
fn order_rejected(status: u16) -> bool {
    matches!(status, 400 | 405 | 406 | 415 | 455 | 501)
}

/// The receiver rejected the audio descriptor shape; try the other layout once.
fn shape_rejected(status: u16) -> bool {
    matches!(status, 400 | 406 | 415 | 455 | 500 | 501)
}

struct Plan {
    uri: String,
    session: Dictionary,
    core_utils: bool,
    fp: Option<FairPlay>,
    shk: [u8; 16],
    shiv: [u8; 16],
}

/// Ports and settings learned from SETUP replies.
#[derive(Default)]
struct Learned {
    record_pending: bool,
    timing_probed: bool,
    event_port: u16,
}

impl Learned {
    fn observe(
        &mut self,
        d: &Dictionary,
        peer: IpAddr,
        timing: &Arc<UdpSocket>,
        tasks: &mut Tasks,
    ) {
        let tp = port_at(d, "timingPort");
        if tp > 0 && !self.timing_probed {
            self.timing_probed = true;
            tasks.0.push(timing::spawn_probes(
                timing.clone(),
                SocketAddr::new(peer, tp),
            ));
        }
        if self.event_port == 0 {
            self.event_port = port_at(d, "eventPort");
        }
    }
}

impl Session {
    pub async fn connect(
        r: &Receiver,
        creds: &Credentials,
        v: VideoParams,
    ) -> Result<Session, AirPlayError> {
        if v.width == 0 || v.height == 0 || v.fps == 0 {
            return Err(AirPlayError::Invalid("video size and fps must be non-zero"));
        }
        timing::boot_now();
        let (mut ctl, keys) = verified_control(r, creds).await?;
        let core_utils = r.features & CORE_UTILS_MASK != 0;
        log::debug!(
            "features {:#x}: CoreUtils {core_utils}, FairPlay {}, streamConnections {}",
            r.features,
            r.features & FEATURE_FAIRPLAY != 0,
            r.features & FEATURE_STREAM_CONNECTIONS != 0
        );
        let fp = if r.features & FEATURE_FAIRPLAY != 0 {
            fairplay(&mut ctl, &keys.shared).await?
        } else {
            None
        };
        let peer = ctl.peer()?;
        let host = match peer.ip() {
            IpAddr::V4(a) => a.to_string(),
            IpAddr::V6(a) => format!("[{a}]"),
        };
        let audio_id = u64::from_be_bytes(rand_bytes()) >> 1;
        let uri = format!("rtsp://{host}:{}/{audio_id}", peer.port());
        let [mac @ .., _] = rand_bytes::<7>();
        let device_id = format!(
            "02:{}",
            mac[1..]
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(":")
        );
        let u: [u8; 16] = rand_bytes();
        let session_uuid = format!(
            "{}-{}-{}-{}-{}",
            hex_upper(&u[..4]),
            hex_upper(&u[4..6]),
            hex_upper(&u[6..8]),
            hex_upper(&u[8..10]),
            hex_upper(&u[10..])
        );
        let mut session = Dictionary::new();
        for (k, v) in [
            ("deviceID", device_id.as_str()),
            ("macAddress", &device_id),
            ("sessionUUID", &session_uuid),
            ("sourceVersion", SOURCE_VERSION),
            ("timingProtocol", "NTP"),
            ("osBuildVersion", "13F69"),
            ("model", "Linux"),
            ("name", crate::control::client_name()),
        ] {
            session.insert(k.into(), Value::String(v.into()));
        }
        session.insert("isScreenMirroringSession".into(), Value::Boolean(true));
        let (shk, shiv) = match &fp {
            Some(f) => (f.key, f.eiv),
            None => (
                keys.control_write[..16].try_into().unwrap(),
                keys.control_read[..16].try_into().unwrap(),
            ),
        };
        let plan = Plan {
            uri,
            session,
            core_utils,
            fp,
            shk,
            shiv,
        };
        let mut accepted = false;
        match build(&mut ctl, r, &keys, plan, v, &mut accepted).await {
            Ok(s) => Ok(s.finish(ctl)),
            Err((e, uri)) => {
                if accepted {
                    let _ = ctl
                        .request("TEARDOWN", &uri, &[], None, Vec::new(), TEARDOWN_TIMEOUT)
                        .await;
                }
                Err(e)
            }
        }
    }

    /// Fails fast once the receiver is known to be gone.
    fn check(&self) -> Result<(), AirPlayError> {
        self.state.borrow().clone().map_or(Ok(()), Err)
    }

    async fn write(&self, pkt: &[u8]) -> Result<(), AirPlayError> {
        self.check()?;
        let res = tokio::time::timeout(WRITE_TIMEOUT, async {
            self.data.lock().await.write_all(pkt).await
        })
        .await;
        let err = match res {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(e)) => AirPlayError::Disconnected(format!("video data channel: {e}")),
            Err(_) => AirPlayError::Disconnected("video data channel stalled".into()),
        };
        fail(&self.state, err.clone());
        Err(err)
    }

    /// avcC record (SPS/PPS). Send before the first frame and again whenever the encoder's
    /// configuration changes (check after every keyframe). `captured`: as for the frame it
    /// precedes.
    pub async fn send_codec_config(
        &mut self,
        avcc: &[u8],
        captured: Instant,
    ) -> Result<(), AirPlayError> {
        if avcc.len() < 7 || avcc[0] != 1 || avcc.len() > 64 * 1024 {
            return Err(AirPlayError::Invalid("not an avcC record"));
        }
        let ts = self.video_ts(captured);
        let kind = PacketKind::CodecConfig {
            width: self.video.width,
            height: self.video.height,
        };
        let pkt = encode_mirror_packet(kind, ts, avcc, &mut self.cipher);
        self.write(&pkt).await
    }

    /// How long after its capture a frame is shown.
    pub fn video_latency(&self) -> Duration {
        self.latency.video
    }

    /// Presentation time of a frame on the clock the receiver syncs to; never goes back.
    fn video_ts(&mut self, captured: Instant) -> u64 {
        self.last_ts = compact(boot_at(captured) + self.latency.video).max(self.last_ts + 1);
        self.last_ts
    }

    /// One access unit, 4-byte big-endian length-prefixed NAL units, shown
    /// [`Session::video_latency`] after `captured`. Audio uses the same clock.
    /// The receiver needs steady traffic: a heartbeat goes out every second after the first
    /// frame, so a static desktop (few captured frames) keeps the session alive.
    pub async fn send_video(
        &mut self,
        nal_len_prefixed: &[u8],
        captured: Instant,
    ) -> Result<(), AirPlayError> {
        if nal_len_prefixed.len() > MAX_VIDEO_PAYLOAD {
            return Err(AirPlayError::Invalid("access unit larger than 16 MiB"));
        }
        let keyframe = avcc_is_keyframe(nal_len_prefixed)
            .ok_or(AirPlayError::Invalid("not AVCC length-prefixed NAL units"))?;
        self.check()?;
        let ts = self.video_ts(captured);
        let pkt = encode_mirror_packet(
            PacketKind::Video { keyframe },
            ts,
            nal_len_prefixed,
            &mut self.cipher,
        );
        self.write(&pkt).await?;
        self.video_started.store(true, Ordering::Release);
        Ok(())
    }

    /// One ALAC frame (352 stereo samples at 44.1 kHz), sent as ChaCha20-Poly1305 RTP to the
    /// screen-audio stream, with a time-announce (sync) packet every second. `captured`: when
    /// its first sample was heard on this PC.
    /// The receiver set up screen audio; without it [`Session::send_audio`] is refused.
    pub fn has_audio(&self) -> bool {
        self.audio.is_some()
    }

    pub async fn send_audio(&mut self, alac: &[u8], captured: Instant) -> Result<(), AirPlayError> {
        if alac.is_empty() || alac.len() > MAX_AUDIO_PAYLOAD {
            return Err(AirPlayError::Invalid(
                "ALAC frame empty or larger than one datagram",
            ));
        }
        self.check()?;
        let latency = self.latency.audio_samples;
        let a = self
            .audio
            .as_mut()
            .ok_or(AirPlayError::Unsupported("screen audio on this receiver"))?;
        let since = captured.saturating_duration_since(*a.at0.get_or_insert(captured));
        let samples = (since.as_nanos() * 44_100 + 500_000_000) / 1_000_000_000;
        let rtp = a.rtp0.wrapping_add(samples as u32);
        let mut pkt = vec![0x80, 0x60];
        pkt.extend_from_slice(&a.seq.to_be_bytes());
        pkt.extend_from_slice(&rtp.to_be_bytes());
        pkt.extend_from_slice(&[0; 4]); // SSRC 0 for mirroring audio
        let mut body = alac.to_vec();
        let mut nonce = [0u8; 12];
        nonce[4..].copy_from_slice(&a.counter.to_le_bytes());
        let tag = a
            .aead
            .encrypt_in_place_detached(&nonce.into(), &pkt[4..12], &mut body)
            .expect("one datagram");
        pkt.extend_from_slice(&body);
        pkt.extend_from_slice(&tag);
        pkt.extend_from_slice(&a.counter.to_le_bytes());
        a.counter += 1;
        a.seq = a.seq.wrapping_add(1);
        if a.last_sync
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
        {
            // Time announce: RTP (rtp - latency) is the playhead at network time `captured`.
            let mut sync = [0u8; 20];
            sync[0] = if a.last_sync.is_none() { 0x90 } else { 0x80 };
            sync[1] = 0xd4;
            sync[3] = 4;
            sync[4..8].copy_from_slice(&rtp.wrapping_sub(latency).to_be_bytes());
            sync[8..16].copy_from_slice(&ntp_at(boot_at(captured)).to_be_bytes());
            sync[16..20].copy_from_slice(&rtp.to_be_bytes());
            a.ctl.send_to(&sync, a.ctl_to).await.or_else(ignore_reset)?;
            a.last_sync = Some(Instant::now());
        }
        a.data
            .send_to(&pkt, a.data_to)
            .await
            .or_else(ignore_reset)?;
        Ok(())
    }

    /// Resolves with the reason once the receiver is gone (data channel closed, heartbeat or
    /// `/feedback` failing). A vanished receiver is detected within about 4 s.
    pub async fn closed(&self) -> AirPlayError {
        let mut rx = self.state.subscribe();
        let got = rx
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|v| v.clone());
        got.unwrap_or_else(|| AirPlayError::Disconnected("session ended".into()))
    }

    pub async fn teardown(self) -> Result<(), AirPlayError> {
        let Session {
            ctl, uri, _tasks, ..
        } = self;
        drop(_tasks);
        let mut ctl = ctl.lock().await;
        let r = ctl
            .request("TEARDOWN", &uri, &[], None, Vec::new(), TEARDOWN_TIMEOUT)
            .await?;
        if r.status != 200 {
            return Err(AirPlayError::Status {
                what: "TEARDOWN",
                status: r.status,
            });
        }
        Ok(())
    }
}

/// Session parts built before the control connection is shared with the keep-alive task.
struct Built {
    uri: String,
    data: TcpStream,
    cipher: StreamCipher,
    video: VideoParams,
    latency: Latency,
    audio: Option<Audio>,
    tasks: Tasks,
}

impl Built {
    fn finish(self, ctl: Control) -> Session {
        let Built {
            uri,
            data,
            cipher,
            video,
            latency,
            audio,
            mut tasks,
        } = self;
        let (state, _) = watch::channel(None);
        let state: Failure = Arc::new(state);
        let ctl = Arc::new(Mutex::new(ctl));
        let (mut rd, wr) = data.into_split();
        let data = Arc::new(Mutex::new(wr));
        let video_started = Arc::new(AtomicBool::new(false));
        // The receiver sends nothing useful on the data channel; EOF or reset means it left.
        let st = state.clone();
        tasks.0.push(tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            let why = loop {
                match rd.read(&mut buf).await {
                    Ok(0) => break "video data channel closed".to_string(),
                    Ok(_) => {}
                    Err(e) => break format!("video data channel: {e}"),
                }
            };
            fail(&st, AirPlayError::Disconnected(why));
        }));
        let (st, wr, started) = (state.clone(), data.clone(), video_started.clone());
        tasks.0.push(tokio::spawn(async move {
            let mut tick = tokio::time::interval(HEARTBEAT_EVERY);
            loop {
                tick.tick().await;
                if !started.load(Ordering::Acquire) {
                    continue;
                }
                let pkt = header(PacketKind::Heartbeat, 0, 0);
                let res = tokio::time::timeout(WRITE_TIMEOUT, async {
                    wr.lock().await.write_all(&pkt).await
                })
                .await;
                if !matches!(res, Ok(Ok(()))) {
                    return fail(
                        &st,
                        AirPlayError::Disconnected("video heartbeat failed".into()),
                    );
                }
            }
        }));
        let (st, c) = (state.clone(), ctl.clone());
        tasks.0.push(tokio::spawn(async move {
            let mut tick = tokio::time::interval(FEEDBACK_EVERY);
            loop {
                tick.tick().await;
                let res = c
                    .lock()
                    .await
                    .request("POST", "/feedback", &[], None, Vec::new(), FEEDBACK_TIMEOUT)
                    .await;
                if let Err(e) = res {
                    return fail(&st, e);
                }
            }
        }));
        Session {
            ctl,
            uri,
            data,
            cipher,
            video,
            latency,
            last_ts: 0,
            video_started,
            audio,
            state,
            _tasks: tasks,
        }
    }
}

async fn setup(
    ctl: &mut Control,
    uri: &str,
    d: Dictionary,
) -> Result<lorikeet_wire::Response, AirPlayError> {
    let body =
        plist_to_bytes(&Value::Dictionary(d)).map_err(|e| AirPlayError::Protocol(e.to_string()))?;
    ctl.request("SETUP", uri, &[], Some(BPLIST), body, REQUEST_TIMEOUT)
        .await
}

async fn record(ctl: &mut Control, p: &Plan) -> Result<u16, AirPlayError> {
    let uuid = p
        .session
        .get("sessionUUID")
        .and_then(Value::as_string)
        .unwrap_or_default()
        .to_string();
    let h = [
        ("Session", uuid.as_str()),
        ("Range", "npt=0-"),
        ("RTP-Info", "seq=0;rtptime=0"),
    ];
    Ok(ctl
        .request("RECORD", &p.uri, &h, None, Vec::new(), REQUEST_TIMEOUT)
        .await?
        .status)
}

fn add_fairplay_root(d: &mut Dictionary, p: &Plan) {
    if let (false, Some(f)) = (p.core_utils, &p.fp) {
        d.insert("ekey".into(), Value::Data(f.ekey.to_vec()));
        d.insert("eiv".into(), Value::Data(f.eiv.to_vec()));
        d.insert("et".into(), uint(32));
    }
}

async fn build(
    ctl: &mut Control,
    r: &Receiver,
    keys: &SessionKeys,
    mut p: Plan,
    v: VideoParams,
    accepted: &mut bool,
) -> Result<Built, (AirPlayError, String)> {
    let uri = p.uri.clone();
    build_inner(ctl, r, keys, &mut p, v, accepted)
        .await
        .map_err(|e| (e, uri))
}

async fn build_inner(
    ctl: &mut Control,
    r: &Receiver,
    keys: &SessionKeys,
    p: &mut Plan,
    v: VideoParams,
    accepted: &mut bool,
) -> Result<Built, AirPlayError> {
    let peer = ctl.peer()?.ip();
    // Tasks aborts on drop, so every early return below also stops what was started.
    let mut tasks = Tasks(Vec::new());
    let [timing_sock, actl, adata]: [UdpSocket; 3] = timing::consecutive_udp(ctl.local_ip()?, 3)
        .map_err(io_err)?
        .try_into()
        .map_err(|_| AirPlayError::Io("UDP allocation".into()))?;
    let timing_sock = Arc::new(timing_sock);
    tasks.0.push(timing::spawn_responder(timing_sock.clone()));
    let timing_port = timing_sock.local_addr().map_err(io_err)?.port();
    p.session
        .insert("timingPort".into(), uint(timing_port.into()));
    let mut learned = Learned {
        record_pending: true,
        ..Learned::default()
    };

    let mut control = p.session.clone();
    control.insert("updateSessionRequest".into(), Value::Boolean(false));
    control.insert(
        "combinedGetInfoWithControlSetup".into(),
        Value::Boolean(true),
    );
    add_fairplay_root(&mut control, p);
    let resp = setup(ctl, &p.uri, control).await?;
    let session_first = match resp.status {
        200 => true,
        s if order_rejected(s) => false,
        status => {
            return Err(AirPlayError::Status {
                what: "SETUP (session)",
                status,
            })
        }
    };
    if session_first {
        *accepted = true;
        let d = reply_dict(&resp.body)?;
        learned.observe(&d, peer, &timing_sock, &mut tasks);
        learned.record_pending = !d
            .get("skipRecord")
            .and_then(Value::as_boolean)
            .unwrap_or(false);
        // CoreUtils receivers prepare the media session on RECORD before the stream SETUPs;
        // a 455 means "streams first".
        if p.core_utils && learned.record_pending {
            match record(ctl, p).await? {
                200 => learned.record_pending = false,
                455 => {}
                status => {
                    return Err(AirPlayError::Status {
                        what: "RECORD",
                        status,
                    })
                }
            }
        }
    }

    let latency = Latency::from_env();
    let audio_key: [u8; 32] = rand_bytes();
    let audio_id = p
        .uri
        .rsplit('/')
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    let actl_port = actl.local_addr().map_err(io_err)?.port();
    let shk = p.core_utils.then_some(&audio_key);
    let mut layout = r.features & FEATURE_STREAM_CONNECTIONS != 0;
    let audio_req = |layout: bool, p: &Plan| {
        let samples = latency.audio_samples;
        let s = streams(vec![audio_stream(
            audio_id, actl_port, shk, layout, samples,
        )]);
        if session_first {
            return s;
        }
        let mut d = p.session.clone();
        d.extend(s);
        add_fairplay_root(&mut d, p);
        d
    };
    let mut resp = setup(ctl, &p.uri, audio_req(layout, p)).await?;
    if shape_rejected(resp.status) {
        layout = !layout;
        resp = setup(ctl, &p.uri, audio_req(layout, p)).await?;
    }
    if resp.status != 200 {
        return Err(AirPlayError::Status {
            what: "SETUP (screen audio)",
            status: resp.status,
        });
    }
    *accepted = true;
    let d = reply_dict(&resp.body)?;
    learned.observe(&d, peer, &timing_sock, &mut tasks);
    if !session_first {
        learned.record_pending = !d
            .get("skipRecord")
            .and_then(Value::as_boolean)
            .unwrap_or(false);
    }
    let (adata_port, actl_port_peer) = reply_stream(&d, 96).map(audio_ports).unwrap_or((0, 0));
    log::debug!(
        "screen audio: streamConnections layout {layout}, receiver data port {adata_port}, control port {actl_port_peer}"
    );

    let video_id = u64::from_be_bytes(rand_bytes()) >> 1;
    let video_uri = p
        .uri
        .rsplit_once('/')
        .map(|(base, _)| format!("{base}/{video_id}"))
        .unwrap_or_default();
    let resp = setup(
        ctl,
        &video_uri,
        streams(vec![video_stream(video_id, &p.shk, &p.shiv, latency.video)]),
    )
    .await?;
    if resp.status != 200 {
        return Err(AirPlayError::Status {
            what: "SETUP (video)",
            status: resp.status,
        });
    }
    let d = reply_dict(&resp.body)?;
    learned.observe(&d, peer, &timing_sock, &mut tasks);
    let data_port = reply_stream(&d, 110)
        .map(|s| port_at(s, "dataPort"))
        .unwrap_or(0);
    if data_port == 0 {
        return Err(AirPlayError::Protocol(
            "video SETUP reply has no dataPort".into(),
        ));
    }
    let socket = match peer {
        IpAddr::V4(_) => TcpSocket::new_v4(),
        IpAddr::V6(_) => TcpSocket::new_v6(),
    }
    .map_err(io_err)?;
    let _ = socket.set_send_buffer_size(VIDEO_SEND_BUFFER);
    let data = tokio::time::timeout(
        DATA_CONNECT_TIMEOUT,
        socket.connect(SocketAddr::new(peer, data_port)),
    )
    .await
    .map_err(|_| AirPlayError::Connect("video data channel: timed out".into()))?
    .map_err(|e| AirPlayError::Connect(format!("video data channel: {e}")))?;
    let _ = data.set_nodelay(true);
    log::debug!(
        "video data channel connected to port {data_port}; event port {}",
        learned.event_port
    );

    if learned.record_pending {
        let status = record(ctl, p).await?;
        if status != 200 {
            return Err(AirPlayError::Status {
                what: "RECORD",
                status,
            });
        }
    }
    if learned.event_port > 0 {
        tasks.0.push(spawn_events(
            SocketAddr::new(peer, learned.event_port),
            &keys.shared,
        ));
    }

    let cipher = if p.core_utils {
        StreamCipher::ChaCha(ChaChaStream::new(&data_stream_key(&keys.shared, video_id)))
    } else {
        let (k, iv) = video_aes_key_iv(&p.shk, video_id);
        StreamCipher::Ctr(Box::new(new_ctr(&k, &iv)))
    };
    log::debug!(
        "video cipher {}; screen audio {}",
        if p.core_utils {
            "ChaCha20-Poly1305 (DataStream key)"
        } else {
            "AES-128-CTR (shk)"
        },
        if p.core_utils && adata_port > 0 && actl_port_peer > 0 {
            "on"
        } else {
            "off"
        }
    );
    // ponytail: screen audio only on CoreUtils receivers (ChaCha `shk`); legacy receivers want
    // AES-CBC with the FairPlay key, add it when such a receiver is in the test matrix.
    let audio = (p.core_utils && adata_port > 0 && actl_port_peer > 0).then(|| Audio {
        data: adata,
        ctl: actl,
        data_to: SocketAddr::new(peer, adata_port),
        ctl_to: SocketAddr::new(peer, actl_port_peer),
        aead: ChaCha20Poly1305::new((&audio_key).into()),
        seq: 1,
        counter: 0,
        rtp0: u32::from_be_bytes(rand_bytes()),
        at0: None,
        last_sync: None,
    });
    Ok(Built {
        latency,
        uri: p.uri.clone(),
        data,
        cipher,
        video: v,
        audio,
        tasks,
    })
}

/// The receiver's event channel: it sends RTSP requests (HAP-encrypted with the event keys);
/// each only needs a 200. Best effort: a failing event channel does not end the session.
fn spawn_events(to: SocketAddr, shared: &[u8]) -> JoinHandle<()> {
    let (read_key, write_key) = event_keys(shared);
    tokio::spawn(async move {
        let Ok(Ok(mut io)) =
            tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(to)).await
        else {
            return;
        };
        let mut hap = Some(Hap::new(&write_key, &read_key));
        let (mut raw, mut plain) = (Vec::new(), Vec::new());
        while let Ok(req) =
            read_message(&mut io, &mut hap, &mut raw, &mut plain, decode_request).await
        {
            if write_message(&mut io, &mut hap, &ok_reply(&req, None, &[]))
                .await
                .is_err()
            {
                return;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_ports_prefer_stream_connections() {
        let s = audio_stream(1, 6001, Some(&[3; 32]), true, 7497);
        assert_eq!(audio_ports(&s), (0, 6001));
        let mut legacy = Dictionary::new();
        legacy.insert("dataPort".into(), uint(7001));
        legacy.insert("controlPort".into(), uint(7002));
        assert_eq!(audio_ports(&legacy), (7001, 7002));
        legacy.insert("dataPort".into(), uint(70_000)); // out of range -> 0
        assert_eq!(audio_ports(&legacy).0, 0);
    }

    #[test]
    fn latency_overrides_are_parsed_and_clamped() {
        assert_eq!(latency_ms(None, 100, 20), 100);
        assert_eq!(latency_ms(Some(" 60 "), 100, 20), 60);
        assert_eq!(latency_ms(Some("1"), 100, 20), 20);
        assert_eq!(latency_ms(Some("99999"), 100, 20), 2000);
        assert_eq!(latency_ms(Some("fast"), 100, 20), 100);
        assert_eq!(AUDIO_LATENCY_MS * 441 / 10, 7497, "what iOS announces");
    }

    #[test]
    fn only_pairing_type_refusals_retry_with_hkp3() {
        let t = |m: &str| PairError::Transport(m.into());
        assert!(hkp_rejected(&PairError::Rejected(1)));
        assert!(hkp_rejected(&PairError::Rejected(6)));
        assert!(hkp_rejected(&t("/pair-setup: HTTP status 470")));
        for no in [
            PairError::Rejected(4), // MaxPeers
            PairError::Rejected(5), // MaxTries
            PairError::Rejected(7), // Busy
            PairError::BadPin,
            PairError::Backoff {
                retry_after_secs: 30,
            },
            t("/pair-setup: HTTP status 500"),
            t("POST /pair-setup: no answer within 5s"),
            t("receiver disconnected: connection closed"),
        ] {
            assert!(!hkp_rejected(&no), "{no:?}");
        }
    }

    #[test]
    fn hostile_setup_replies_are_errors_not_panics() {
        assert!(reply_dict(b"not a plist").is_err());
        let array = plist_to_bytes(&Value::Array(vec![])).unwrap();
        assert!(reply_dict(&array).is_err());
        let mut d = Dictionary::new();
        d.insert("streams".into(), Value::String("x".into()));
        assert!(reply_stream(&d, 110).is_none());
    }
}
