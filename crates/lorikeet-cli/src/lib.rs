//! The `lorikeet` CLI pipeline: receiver lookup and capture -> encode -> AirPlay session.
//! `main.rs` wires it to real capture/loopback; tests drive it with synthetic frames and the
//! fake receiver from `lorikeet-airplay` (feature `testing`).
use std::collections::VecDeque;
use std::future::Future;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lorikeet_airplay::{AirPlayError, Credentials, Receiver, Session, VideoParams};
use lorikeet_audio::{PcmChunk, ALAC_FRAME_SAMPLES, SAMPLE_RATE};
use lorikeet_capture::Frame;
use lorikeet_encode::{EncodeError, Encoded, Encoder};
use rand::RngCore;
use tokio::sync::{mpsc, oneshot};

/// An idle desktop yields no capture frames; re-encode the last one at least this often.
const IDLE_REFRESH: Duration = Duration::from_secs(1);
const KEYFRAME_EVERY: Duration = Duration::from_secs(2);
const TICK: Duration = Duration::from_millis(10);
/// Loopback delivers nothing while the PC is silent; fill with silence once this far behind.
const AUDIO_SLACK_FRAMES: u64 = SAMPLE_RATE as u64 / 10;
/// Drop buffered audio beyond this (stereo frames) instead of drifting ever later.
const AUDIO_MAX_BUFFER: usize = SAMPLE_RATE as usize / 2;
const MIN_BITRATE_KBPS: u32 = 1000;
/// A video write slower than this means the socket buffer is full: lower the bitrate.
const BACKLOG_WRITE: Duration = Duration::from_millis(100);
const BITRATE_RECOVER_AFTER: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum SendError {
    /// The receiver went away (detail in the field, shown with `-v`).
    #[error("receiver disconnected")]
    Disconnected(String),
    #[error("{0}")]
    AirPlay(AirPlayError),
    #[error("video encoder: {0}")]
    Encode(EncodeError),
    #[error("screen capture stopped")]
    CaptureEnded,
}

/// Process exit code for the result of [`mirror`]: 0 stopped by the user, 2 receiver gone,
/// 1 anything else.
pub fn exit_code(r: &Result<(), SendError>) -> i32 {
    match r {
        Ok(()) => 0,
        Err(SendError::Disconnected(_)) => 2,
        Err(_) => 1,
    }
}

/// A random UUID-shaped controller id for pairing.
pub fn controller_id() -> String {
    let mut u = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut u);
    let h: String = u.iter().map(|b| format!("{b:02X}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// The receiver the user named: by IP address, name or device id (case-insensitive). Only its
/// IPv4 addresses are kept when it has any (IPv6 link-local lacks a scope id here).
pub fn pick(found: &[Receiver], target: &str) -> Option<Receiver> {
    let ip: Option<IpAddr> = target.parse().ok();
    let mut r = found
        .iter()
        .find(|r| match ip {
            Some(ip) => r.addrs.contains(&ip),
            None => r.name.eq_ignore_ascii_case(target) || r.id.eq_ignore_ascii_case(target),
        })?
        .clone();
    if r.addrs.iter().any(IpAddr::is_ipv4) {
        r.addrs.retain(IpAddr::is_ipv4);
    }
    if let Some(ip) = ip {
        r.addrs.retain(|a| *a == ip);
    }
    Some(r)
}

/// Encoder size for a `w`x`h` source: fits 1920x1080 keeping the aspect ratio, even sides.
pub fn fit_1080p(w: u32, h: u32) -> (u32, u32) {
    let scale = f64::min(
        1.0,
        f64::min(1920.0 / w.max(1) as f64, 1080.0 / h.max(1) as f64),
    );
    let even = |v: f64| ((v as u32) & !1).max(2);
    (even(w as f64 * scale), even(h as f64 * scale))
}

#[derive(Debug, Clone, Copy)]
pub struct SendOptions {
    pub fps: u32,
    pub bitrate_kbps: u32,
    /// `LORIKEET_ALAC=verbatim`: uncompressed ALAC frames (bring-up switch).
    pub verbatim_alac: bool,
}

/// Video source: an encoder on the device the frames live on, the first captured frame (its
/// size chose the encoder size) and the rest of the capture stream.
pub struct Video {
    pub encoder: Encoder,
    pub first: Frame,
    pub frames: mpsc::Receiver<Frame>,
}

/// Switches that act on a running session.
#[derive(Debug)]
pub struct Controls {
    paused: AtomicBool,
    /// Audio gain in percent; 0 is silence.
    gain: AtomicU8,
}

impl Default for Controls {
    fn default() -> Self {
        Controls {
            paused: AtomicBool::new(false),
            gain: AtomicU8::new(100),
        }
    }
}

impl Controls {
    /// Freezes the picture on the last frame and silences audio; the session stays up.
    pub fn set_paused(&self, on: bool) {
        self.paused.store(on, Relaxed);
    }

    pub fn paused(&self) -> bool {
        self.paused.load(Relaxed)
    }

    /// Volume in percent, clamped to 0..=100.
    pub fn set_gain(&self, percent: u8) {
        self.gain.store(percent.min(100), Relaxed);
    }

    /// The gain to apply right now.
    pub fn gain(&self) -> u8 {
        if self.paused() {
            0
        } else {
            self.gain.load(Relaxed)
        }
    }
}

/// Another picture source for a running session. Its frames must live on the device of the
/// session's encoder; other sizes are letterboxed, so the receiver notices nothing.
pub struct NewSource {
    pub first: Frame,
    pub frames: mpsc::Receiver<Frame>,
    /// Fires once the old source is no longer read and may be stopped.
    pub taken: oneshot::Sender<()>,
}

/// Live control of [`mirror_notify`].
pub struct Live {
    pub controls: Arc<Controls>,
    pub sources: mpsc::Receiver<NewSource>,
}

/// Connects to `r` and mirrors until `stop` resolves (TEARDOWN, `Ok`) or the receiver goes
/// away (`Err(Disconnected)`, noticed within 5 s). `audio` is the system-audio loopback;
/// silence is sent while it delivers nothing (or when it is `None`).
pub async fn mirror(
    r: &Receiver,
    creds: &Credentials,
    video: Video,
    audio: Option<mpsc::Receiver<PcmChunk>>,
    opts: SendOptions,
    stop: impl Future<Output = ()>,
) -> Result<(), SendError> {
    let live = Live {
        controls: Arc::default(),
        sources: mpsc::channel(1).1,
    };
    mirror_notify(r, creds, video, audio, opts, live, stop, || {}).await
}

/// [`mirror`], calling `connected` once the session is established (the GUI's "streaming")
/// and obeying `live`.
#[allow(clippy::too_many_arguments)]
pub async fn mirror_notify(
    r: &Receiver,
    creds: &Credentials,
    video: Video,
    mut audio: Option<mpsc::Receiver<PcmChunk>>,
    opts: SendOptions,
    mut live: Live,
    stop: impl Future<Output = ()>,
    connected: impl FnOnce(),
) -> Result<(), SendError> {
    let Video {
        encoder,
        first,
        mut frames,
    } = video;
    let (width, height) = encoder.encode_size();
    log::debug!(
        "encoder {} ({}), {width}x{height} at {} kbit/s",
        encoder.encoder_name(),
        if encoder.is_hardware() {
            "hardware"
        } else {
            "software"
        },
        opts.bitrate_kbps
    );
    tokio::pin!(stop);
    // Pairing, FairPlay and SETUP can take seconds; Ctrl-C must work there too. Dropping the
    // half-built session aborts its background tasks and closes the control connection,
    // which ends the session on the receiver (there is no session URI to TEARDOWN yet).
    let connect = Session::connect(
        r,
        creds,
        VideoParams {
            width,
            height,
            fps: opts.fps,
        },
    );
    let mut session = tokio::select! {
        biased;
        () = &mut stop => {
            log::debug!("stopped while connecting");
            return Ok(());
        }
        s = connect => s.map_err(|e| match e {
            AirPlayError::Disconnected(d) => SendError::Disconnected(d),
            e => SendError::AirPlay(e),
        })?,
    };
    log::debug!("session established");
    connected();
    let mut v = VideoState::new(encoder, opts);
    let mut a = AudioPump {
        verbatim: opts.verbatim_alac,
        enabled: true,
        ..AudioPump::default()
    };
    v.frame(&mut session, first).await?;
    // The newest frame not shown yet: captured during a pause, or a new source's first.
    let mut held: Option<Frame> = None;
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            () = &mut stop => break,
            why = session.closed() => return Err(SendError::Disconnected(why.to_string())),
            Some(n) = live.sources.recv() => {
                frames = n.frames;
                held = Some(n.first);
                let _ = n.taken.send(());
            }
            f = frames.recv() => match f {
                Some(f) if live.controls.paused() => held = Some(f),
                Some(f) => {
                    held = None;
                    v.frame(&mut session, f).await?;
                }
                None => {
                    // Not the receiver's fault: say goodbye so the TV leaves the frozen picture.
                    if let Err(e) = session.teardown().await {
                        log::warn!("TEARDOWN failed: {e}");
                    }
                    return Err(SendError::CaptureEnded);
                }
            },
            c = recv(&mut audio), if audio.is_some() => match c {
                Some(c) => a.push(c),
                None => audio = None, // loopback ended: keep the audio clock running on silence
            },
            _ = tick.tick() => {
                a.pump(&mut session, live.controls.gain()).await?;
                if !live.controls.paused() {
                    if let Some(f) = held.take() {
                        v.frame(&mut session, f).await?;
                    }
                }
                v.refresh_if_idle(&mut session).await?;
            }
        }
    }
    log::debug!("stopping: TEARDOWN");
    if let Err(e) = session.teardown().await {
        log::warn!("TEARDOWN failed: {e}");
    }
    Ok(())
}

async fn recv(rx: &mut Option<mpsc::Receiver<PcmChunk>>) -> Option<PcmChunk> {
    rx.as_mut()?.recv().await
}

/// A send failed mid-stream: anything but a bad argument means the receiver is gone.
fn lost(e: AirPlayError) -> SendError {
    match e {
        AirPlayError::Invalid(_) | AirPlayError::Unsupported(_) => SendError::AirPlay(e),
        e => SendError::Disconnected(e.to_string()),
    }
}

struct VideoState {
    enc: Arc<Mutex<Encoder>>,
    last: Option<(Frame, Instant)>,
    last_encode: Instant,
    last_key: Option<Instant>,
    avcc_sent: Vec<u8>,
    target_kbps: u32,
    kbps: u32,
    last_rate_change: Instant,
    sent: u64,
}

impl VideoState {
    fn new(mut enc: Encoder, opts: SendOptions) -> Self {
        enc.request_keyframe(); // keyframe on connect
        let now = Instant::now();
        VideoState {
            enc: Arc::new(Mutex::new(enc)),
            last: None,
            last_encode: now,
            last_key: None,
            avcc_sent: Vec::new(),
            target_kbps: opts.bitrate_kbps,
            kbps: opts.bitrate_kbps,
            last_rate_change: now,
            sent: 0,
        }
    }

    fn enc(&self) -> std::sync::MutexGuard<'_, Encoder> {
        self.enc.lock().unwrap_or_else(|p| p.into_inner())
    }

    async fn frame(&mut self, s: &mut Session, f: Frame) -> Result<(), SendError> {
        self.last = Some((f.clone(), Instant::now()));
        self.encode(s, f).await
    }

    /// Capture only delivers changed frames; keep the receiver fed with a re-encode of the
    /// last texture (a cheap P-frame, or the periodic IDR) instead of repeating old packets.
    async fn refresh_if_idle(&mut self, s: &mut Session) -> Result<(), SendError> {
        if self.last_encode.elapsed() < IDLE_REFRESH {
            return Ok(());
        }
        let Some((f, at)) = &self.last else {
            return Ok(());
        };
        let f = Frame {
            pts: f.pts + at.elapsed(),
            ..f.clone()
        };
        self.encode(s, f).await
    }

    async fn encode(&mut self, s: &mut Session, f: Frame) -> Result<(), SendError> {
        self.last_encode = Instant::now();
        if self.last_key.is_none_or(|t| t.elapsed() >= KEYFRAME_EVERY) {
            self.enc().request_keyframe();
        }
        let enc = self.enc.clone();
        // The hardware MFT can wait up to ~40 ms for output; keep that off the async workers.
        let out = tokio::task::spawn_blocking(move || {
            enc.lock().unwrap_or_else(|p| p.into_inner()).encode(&f)
        })
        .await
        .map_err(|e| {
            SendError::Encode(EncodeError::InvalidConfig(if e.is_panic() {
                "encoder panicked"
            } else {
                "encoder task cancelled"
            }))
        })?;
        match out {
            Ok(packets) => self.send(s, packets).await,
            Err(EncodeError::Timeout) => {
                log::debug!("encoder busy, frame skipped");
                Ok(())
            }
            Err(e) => Err(SendError::Encode(e)),
        }
    }

    async fn send(&mut self, s: &mut Session, packets: Vec<Encoded>) -> Result<(), SendError> {
        for p in packets {
            if p.is_keyframe {
                self.last_key = Some(Instant::now());
                let avcc = self.enc().avcc_config();
                if !avcc.is_empty() && avcc != self.avcc_sent {
                    log::debug!("sending codec config ({} bytes)", avcc.len());
                    s.send_codec_config(&avcc).await.map_err(lost)?;
                    self.avcc_sent = avcc;
                }
            }
            if self.avcc_sent.is_empty() {
                continue; // nothing decodable before the first SPS/PPS
            }
            let t = Instant::now();
            s.send_video(&p.nals_avcc, p.pts).await.map_err(lost)?;
            self.sent += 1;
            if self.sent == 1 {
                log::debug!(
                    "first video frame sent ({} bytes, keyframe {})",
                    p.nals_avcc.len(),
                    p.is_keyframe
                );
            }
            self.adapt_bitrate(t.elapsed());
        }
        Ok(())
    }

    /// Drops the bitrate by a quarter when a write backs up; creeps back up after 5 calm s.
    fn adapt_bitrate(&mut self, write: Duration) {
        let next = if write > BACKLOG_WRITE {
            (self.kbps * 3 / 4).max(MIN_BITRATE_KBPS)
        } else if self.kbps < self.target_kbps
            && self.last_rate_change.elapsed() >= BITRATE_RECOVER_AFTER
        {
            (self.kbps + self.target_kbps / 10).min(self.target_kbps)
        } else {
            return;
        };
        self.last_rate_change = Instant::now();
        if next != self.kbps {
            log::debug!(
                "bitrate {} -> {next} kbit/s (video write took {write:?})",
                self.kbps
            );
            self.kbps = next;
            self.enc().set_bitrate(next);
        }
    }
}

/// Screen audio on a wall-clock timeline: loopback PCM when there is some, silence otherwise,
/// cut into 352-frame ALAC packets with continuous timestamps.
#[derive(Default)]
struct AudioPump {
    pcm: VecDeque<i16>,
    start: Option<Instant>,
    /// Stereo frames sent so far; the next packet's pts.
    sent: u64,
    verbatim: bool,
    enabled: bool,
}

impl AudioPump {
    fn push(&mut self, c: PcmChunk) {
        self.pcm.extend(c.samples);
        let excess = self.pcm.len().saturating_sub(AUDIO_MAX_BUFFER * 2) & !1;
        self.pcm.drain(..excess);
    }

    /// Fills the gap to the wall clock with silence and returns how many frames it added.
    fn fill_silence(&mut self, now: Instant) -> u64 {
        let start = *self.start.get_or_insert(now);
        let due = (now - start).as_nanos() as u64 * u64::from(SAMPLE_RATE) / 1_000_000_000;
        let have = self.sent + self.pcm.len() as u64 / 2;
        if due <= have + AUDIO_SLACK_FRAMES {
            return 0;
        }
        let gap = due - have;
        self.pcm.extend(std::iter::repeat_n(0, gap as usize * 2));
        gap
    }

    /// The next complete ALAC packet's PCM at `gain` percent, and its pts.
    fn next_packet(&mut self, gain: u8) -> Option<(Vec<i16>, Duration)> {
        if self.pcm.len() < ALAC_FRAME_SAMPLES * 2 {
            return None;
        }
        let scale = |s: i16| (i32::from(s) * i32::from(gain) / 100) as i16;
        let pcm: Vec<i16> = self
            .pcm
            .drain(..ALAC_FRAME_SAMPLES * 2)
            .map(scale)
            .collect();
        let pts = Duration::from_nanos(self.sent * 1_000_000_000 / u64::from(SAMPLE_RATE));
        self.sent += ALAC_FRAME_SAMPLES as u64;
        Some((pcm, pts))
    }

    async fn pump(&mut self, s: &mut Session, gain: u8) -> Result<(), SendError> {
        if !self.enabled {
            return Ok(());
        }
        self.fill_silence(Instant::now());
        while let Some((pcm, pts)) = self.next_packet(gain) {
            let alac = if self.verbatim {
                lorikeet_audio::try_encode_alac_frame_verbatim(&pcm)
            } else {
                lorikeet_audio::try_encode_alac_frame(&pcm)
            };
            let alac =
                alac.map_err(|e| SendError::AirPlay(AirPlayError::Io(format!("ALAC: {e}"))))?;
            match s.send_audio(&alac, pts).await {
                Ok(()) => {}
                Err(AirPlayError::Unsupported(why)) => {
                    log::debug!("no screen audio: {why}");
                    self.enabled = false;
                    return Ok(());
                }
                Err(e) => return Err(lost(e)),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rx(name: &str, id: &str, addrs: &[&str]) -> Receiver {
        Receiver {
            id: id.into(),
            name: name.into(),
            model: "AppleTV14,1".into(),
            addrs: addrs.iter().map(|a| a.parse().unwrap()).collect(),
            port: 7000,
            features: 0,
            requires_pin: true,
        }
    }

    #[test]
    fn pick_by_name_id_or_ip_keeps_ipv4() {
        let found = [
            rx("Living Room", "AA:BB", &["fe80::1", "192.0.2.10"]),
            rx("Other", "CC", &["10.0.0.2"]),
        ];
        let addrs = |r: Option<Receiver>| {
            r.map(|r| r.addrs.iter().map(ToString::to_string).collect::<Vec<_>>())
        };
        assert_eq!(
            addrs(pick(&found, "living room")),
            Some(vec!["192.0.2.10".into()])
        );
        assert_eq!(
            addrs(pick(&found, "aa:bb")),
            Some(vec!["192.0.2.10".into()])
        );
        assert_eq!(pick(&found, "192.0.2.10").unwrap().name, "Living Room");
        assert_eq!(pick(&found, "10.0.0.2").unwrap().name, "Other");
        assert!(pick(&found, "10.0.0.9").is_none());
        let v6_only = [rx("V6", "x", &["fe80::2"])];
        assert_eq!(pick(&v6_only, "V6").unwrap().addrs.len(), 1);
    }

    #[test]
    fn fit_keeps_aspect_and_even_sides() {
        assert_eq!(fit_1080p(3840, 2160), (1920, 1080));
        assert_eq!(fit_1080p(2560, 1440), (1920, 1080));
        assert_eq!(fit_1080p(1280, 720), (1280, 720));
        assert_eq!(fit_1080p(3440, 1440), (1920, 802));
        assert_eq!(fit_1080p(1366, 767), (1366, 766));
    }

    #[test]
    fn exit_codes() {
        assert_eq!(exit_code(&Ok(())), 0);
        assert_eq!(exit_code(&Err(SendError::Disconnected("x".into()))), 2);
        assert_eq!(
            SendError::Disconnected("x".into()).to_string(),
            "receiver disconnected"
        );
        assert_eq!(exit_code(&Err(SendError::CaptureEnded)), 1);
    }

    #[test]
    fn audio_fills_silence_and_keeps_pts_continuous() {
        let mut a = AudioPump::default();
        let t0 = Instant::now();
        assert_eq!(a.fill_silence(t0), 0); // starts the clock
                                           // 200 ms with no loopback data: about 8820 frames of silence.
        let added = a.fill_silence(t0 + Duration::from_millis(200));
        assert!((8800..=8830).contains(&added), "{added}");
        let mut pts = Vec::new();
        while let Some((pcm, p)) = a.next_packet(100) {
            assert!(pcm.iter().all(|s| *s == 0));
            pts.push(p);
        }
        assert_eq!(pts.len(), added as usize / 352);
        assert_eq!(
            pts[1] - pts[0],
            Duration::from_nanos(352 * 1_000_000_000 / 44_100)
        );
        // Real audio arriving on time adds no silence.
        a.push(PcmChunk {
            samples: vec![7; 4410 * 2],
            pts: Duration::ZERO,
        });
        assert_eq!(a.fill_silence(t0 + Duration::from_millis(250)), 0);
        let (pcm, p) = a.next_packet(100).unwrap();
        assert!(pcm.contains(&7));
        let step = (p - *pts.last().unwrap())
            .as_nanos()
            .abs_diff((pts[1] - pts[0]).as_nanos());
        assert!(
            step <= 1,
            "pts continue at one packet per 352 frames (ns rounding)"
        );
    }

    #[test]
    fn gain_scales_pcm_and_pause_silences() {
        let mut a = AudioPump::default();
        a.push(PcmChunk {
            samples: [i16::MIN, 1000].repeat(ALAC_FRAME_SAMPLES * 3),
            pts: Duration::ZERO,
        });
        let c = Controls::default();
        assert_eq!(a.next_packet(c.gain()).unwrap().0[..2], [i16::MIN, 1000]);
        c.set_gain(50);
        assert_eq!(a.next_packet(c.gain()).unwrap().0[..2], [-16384, 500]);
        c.set_paused(true);
        assert_eq!(a.next_packet(c.gain()).unwrap().0[..2], [0, 0]);
        c.set_paused(false);
        c.set_gain(255);
        assert_eq!(c.gain(), 100, "clamped; pause does not lose the volume");
    }

    #[test]
    fn audio_buffer_is_bounded() {
        let mut a = AudioPump::default();
        a.push(PcmChunk {
            samples: vec![1; SAMPLE_RATE as usize * 4],
            pts: Duration::ZERO,
        });
        assert_eq!(a.pcm.len(), AUDIO_MAX_BUFFER * 2);
    }
}
