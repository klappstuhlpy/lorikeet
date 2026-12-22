//! One control connection: pairing, FairPlay, SETUP, and the media sockets it opens.
use std::net::IpAddr;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use aes::cipher::StreamCipher as _;
use ed25519_dalek::{Signer, Verifier, VerifyingKey};
use lorikeet_airplay::{boot_now, new_ctr, ntp_at, video_aes_key_iv, Ctr};
use lorikeet_fairplay as fp;
use plist::{Dictionary, Value};
use sha2::{Digest, Sha512};
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::task::JoinSet;
use x25519_dalek::{EphemeralSecret, PublicKey};

use crate::rtsp::{self, Reply, Request};
use crate::{advert, clean, Emit, Event, Shared};

/// An idle sender still posts `/feedback` every couple of seconds.
const IDLE: Duration = Duration::from_secs(60);
/// Larger than any 4K key frame.
const MAX_PACKET: usize = 8 * 1024 * 1024;
const MIRROR: u64 = 110;
const AUDIO: u64 = 96;
/// Media sockets per connection: timing, video and audio, with room for renegotiation.
const MAX_MEDIA: usize = 12;

/// The second half of pair-verify.
struct Verify {
    theirs: [u8; 32],
    ours: [u8; 32],
    their_key: VerifyingKey,
    cipher: Ctr,
    secret: [u8; 32],
}

/// The one-mirroring-at-a-time slot; `Disconnected` follows `Connected` however it ends.
struct Slot {
    shared: Arc<Shared>,
    announced: bool,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.shared.mirroring.store(false, Ordering::SeqCst);
        if self.announced {
            (self.shared.emit)(Event::Disconnected);
        }
    }
}

struct Conn {
    shared: Arc<Shared>,
    peer: IpAddr,
    local: IpAddr,
    verify: Option<Verify>,
    /// Set once pair-verify succeeded.
    secret: Option<[u8; 32]>,
    fp: Option<fp::FpSession>,
    /// The stream master key from the first SETUP.
    key: Option<[u8; 16]>,
    iv: Option<[u8; 16]>,
    name: String,
    // Field order: the media tasks stop before the slot reports the disconnect.
    media: JoinSet<()>,
    slot: Option<Slot>,
    done: bool,
}

pub async fn run(shared: Arc<Shared>, mut stream: TcpStream, peer: IpAddr) {
    let Ok(local) = stream.local_addr().map(|a| a.ip()) else {
        return;
    };
    let mut c = Conn {
        shared,
        peer,
        local,
        verify: None,
        secret: None,
        fp: None,
        key: None,
        iv: None,
        name: String::new(),
        media: JoinSet::new(),
        slot: None,
        done: false,
    };
    let mut buf = Vec::new();
    while !c.done {
        let Ok(Ok(Some(req))) = tokio::time::timeout(IDLE, rtsp::read(&mut stream, &mut buf)).await
        else {
            break;
        };
        let reply = c.handle(&req).await;
        log::debug!("{} {} -> {}", req.method, req.uri, reply.status);
        if rtsp::write(&mut stream, &req, reply).await.is_err() {
            break;
        }
    }
    // Abort the media tasks and wait, so no frame is emitted after `Disconnected`.
    c.media.shutdown().await;
}

fn bplist(d: Dictionary) -> Reply {
    let mut out = Vec::new();
    match Value::Dictionary(d).to_writer_binary(&mut out) {
        Ok(()) => Reply::data("application/x-apple-binary-plist", out),
        Err(_) => Reply::status("500 Internal Server Error"),
    }
}

fn dict<const N: usize>(items: [(&str, Value); N]) -> Dictionary {
    items.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

fn int(n: impl Into<plist::Integer>) -> Value {
    Value::Integer(n.into())
}

fn sha16(label: &str, data: &[u8]) -> [u8; 16] {
    let d = Sha512::new()
        .chain_update(label)
        .chain_update(data)
        .finalize();
    d[..16].try_into().expect("SHA-512 is 64 bytes")
}

impl Conn {
    async fn handle(&mut self, req: &Request) -> Reply {
        let path = req.uri.split('?').next().unwrap_or("");
        match (req.method.as_str(), path) {
            ("GET", "/info") => self.info(req),
            ("POST", "/pair-setup") if req.body.len() == 32 => Reply::data(
                "application/octet-stream",
                self.shared.identity.key.verifying_key().to_bytes().to_vec(),
            ),
            ("POST", "/pair-verify") => self.pair_verify(&req.body),
            ("POST", "/fp-setup") => self.fp_setup(&req.body),
            ("SETUP", _) => self.setup(&req.body).await,
            ("RECORD", _) => Reply {
                headers: vec![
                    ("Audio-Latency", "11025".into()),
                    ("Audio-Jack-Status", "connected; type=analog".into()),
                ],
                ..Reply::ok()
            },
            ("GET_PARAMETER", _) if req.content_type == "text/parameters" => {
                Reply::data("text/parameters", b"volume: 0.000000\r\n".to_vec())
            }
            ("TEARDOWN", _) => self.teardown(&req.body),
            ("OPTIONS", _) => Reply {
                headers: vec![(
                    "Public",
                    "SETUP, RECORD, FLUSH, TEARDOWN, OPTIONS, GET_PARAMETER, SET_PARAMETER".into(),
                )],
                ..Reply::ok()
            },
            ("SET_PARAMETER", _) => {
                // Only the phone that is mirroring; anyone else on the network is ignored.
                if self.slot.is_some() {
                    self.volume(&req.body);
                }
                Reply::ok()
            }
            ("FLUSH", _) | ("POST", "/feedback" | "/audioMode") => Reply::ok(),
            _ => Reply::status("404 Not Found"),
        }
    }

    fn info(&self, req: &Request) -> Reply {
        let id = &self.shared.identity;
        let mut out = Dictionary::new();
        if req.content_type == "application/x-apple-binary-plist" {
            // The first request only asks for the TXT record, as it would be on mDNS.
            let txt = advert::airplay_txt(id)
                .into_iter()
                .flat_map(|(k, v)| {
                    let entry = format!("{k}={v}");
                    std::iter::once(entry.len() as u8).chain(entry.into_bytes())
                })
                .collect();
            out.insert("txtAirPlay".into(), Value::Data(txt));
            return bplist(out);
        }
        let display = dict([
            ("uuid", "e0ff8a27-6738-3d56-8a16-cc53aacee925".into()),
            ("width", int(1920)),
            ("height", int(1080)),
            ("widthPixels", int(1920)),
            ("heightPixels", int(1080)),
            ("widthPhysical", int(0)),
            ("heightPhysical", int(0)),
            ("rotation", false.into()),
            ("overscanned", false.into()),
            ("refreshRate", (1.0 / 60.0).into()),
            ("maxFPS", int(60)),
            ("features", int(14)),
        ]);
        let audio = |kind: u64| {
            Value::Dictionary(dict([
                ("type", int(kind)),
                ("audioInputFormats", int(0x03ff_fffc)),
                ("audioOutputFormats", int(0x03ff_fffc)),
            ]))
        };
        let latency = |kind: u64| {
            Value::Dictionary(dict([
                ("type", int(kind)),
                ("audioType", "default".into()),
                ("inputLatencyMicros", int(0)),
                ("outputLatencyMicros", false.into()),
            ]))
        };
        bplist(dict([
            ("deviceID", id.device_id().into()),
            ("macAddress", id.device_id().into()),
            (
                "pk",
                Value::Data(id.key.verifying_key().to_bytes().to_vec()),
            ),
            ("features", int(advert::FEATURES)),
            ("name", id.name.clone().into()),
            ("model", advert::MODEL.into()),
            ("sourceVersion", advert::VERSION.into()),
            ("vv", int(2)),
            ("statusFlags", int(68)),
            ("keepAliveLowPower", true.into()),
            ("keepAliveSendStatsAsBody", true.into()),
            ("initialVolume", 0.0.into()),
            ("audioFormats", Value::Array(vec![audio(100), audio(101)])),
            (
                "audioLatencies",
                Value::Array(vec![latency(100), latency(101)]),
            ),
            ("displays", Value::Array(vec![Value::Dictionary(display)])),
        ]))
    }

    fn pair_verify(&mut self, body: &[u8]) -> Reply {
        let refused = Reply::status("470 Connection Authorization Required");
        match (body.first(), body.len()) {
            (Some(1), 68) => {
                let theirs: [u8; 32] = body[4..36].try_into().expect("length checked");
                let Ok(their_key) =
                    VerifyingKey::from_bytes(body[36..68].try_into().expect("length checked"))
                else {
                    return refused;
                };
                let eph = EphemeralSecret::random_from_rng(rand::rngs::OsRng);
                let ours = PublicKey::from(&eph).to_bytes();
                let secret = eph.diffie_hellman(&PublicKey::from(theirs)).to_bytes();
                let mut cipher = new_ctr(
                    &sha16("Pair-Verify-AES-Key", &secret),
                    &sha16("Pair-Verify-AES-IV", &secret),
                );
                let mut sig = self
                    .shared
                    .identity
                    .key
                    .sign(&[ours, theirs].concat())
                    .to_bytes();
                cipher.apply_keystream(&mut sig);
                self.secret = None;
                self.verify = Some(Verify {
                    theirs,
                    ours,
                    their_key,
                    cipher,
                    secret,
                });
                Reply::data("application/octet-stream", [&ours[..], &sig].concat())
            }
            (Some(0), 68) => {
                let Some(mut v) = self.verify.take() else {
                    return refused;
                };
                let mut sig: [u8; 64] = body[4..68].try_into().expect("length checked");
                v.cipher.apply_keystream(&mut sig);
                let signed = [v.theirs, v.ours].concat();
                if v.their_key.verify(&signed, &sig.into()).is_err() {
                    self.done = true;
                    return refused;
                }
                self.secret = Some(v.secret);
                Reply::data("application/octet-stream", Vec::new())
            }
            _ => refused,
        }
    }

    fn fp_setup(&mut self, body: &[u8]) -> Reply {
        let octets = |b| Reply::data("application/octet-stream", b);
        let res = match body.len() {
            16 => fp::receiver_setup(body).map(octets),
            _ => fp::receiver_handshake(body).map(|(m4, session)| {
                self.fp = Some(session);
                octets(m4)
            }),
        };
        res.unwrap_or_else(|_| Reply::status("400 Bad Request"))
    }

    async fn setup(&mut self, body: &[u8]) -> Reply {
        let Some(secret) = self.secret else {
            return Reply::status("403 Forbidden");
        };
        let Ok(req) = plist::from_bytes::<Dictionary>(body) else {
            return Reply::status("400 Bad Request");
        };
        while self.media.try_join_next().is_some() {}
        if self.media.len() >= MAX_MEDIA {
            return Reply::status("453 Not Enough Bandwidth");
        }
        let mut out = Dictionary::new();
        if let Some(ekey) = req.get("ekey").and_then(Value::as_data) {
            let Some(Ok(raw)) = self.fp.as_ref().map(|s| fp::decrypt_stream_key(s, ekey)) else {
                return Reply::status("400 Bad Request");
            };
            if self.slot.is_none() {
                if self.shared.mirroring.swap(true, Ordering::SeqCst) {
                    return Reply::status("453 Not Enough Bandwidth");
                }
                self.slot = Some(Slot {
                    shared: self.shared.clone(),
                    announced: false,
                });
            }
            self.key = Some(fp::derive_stream_master_key(&raw, Some(&secret)));
            let eiv = req.get("eiv").and_then(Value::as_data);
            self.iv = eiv.and_then(|v| v.try_into().ok());
            let name = req.get("name").and_then(Value::as_string).unwrap_or("");
            self.name = clean(name, 64);
            let port = req.get("timingPort").and_then(Value::as_unsigned_integer);
            let Ok(local) = self.timing(port.unwrap_or(0) as u16).await else {
                return Reply::status("500 Internal Server Error");
            };
            out.insert("timingPort".into(), int(local));
            out.insert("eventPort".into(), int(0));
        }
        let streams = req.get("streams").and_then(Value::as_array);
        let mut answers = Vec::new();
        for s in streams.into_iter().flatten().take(4) {
            let Some(s) = s.as_dictionary() else { continue };
            let kind = s.get("type").and_then(Value::as_unsigned_integer);
            let answer = match kind {
                Some(MIRROR) => {
                    // A u64 the sender may encode as a negative signed integer.
                    let id = s.get("streamConnectionID").and_then(|v| {
                        v.as_unsigned_integer()
                            .or_else(|| v.as_signed_integer().map(|i| i as u64))
                    });
                    match id {
                        Some(id) => self.mirror(id).await,
                        None => None,
                    }
                }
                Some(AUDIO) => self.audio().await,
                _ => None,
            };
            match answer {
                Some(a) => answers.push(Value::Dictionary(a)),
                None => return Reply::status("400 Bad Request"),
            }
        }
        if !answers.is_empty() {
            out.insert("streams".into(), Value::Array(answers));
        }
        bplist(out)
    }

    /// NTP timing: the receiver asks, the sender answers. Returns our port.
    async fn timing(&mut self, their_port: u16) -> std::io::Result<u16> {
        let sock = UdpSocket::bind((self.local, 0)).await?;
        let port = sock.local_addr()?.port();
        let to = (self.peer, their_port);
        self.media.spawn(async move {
            let mut buf = [0u8; 128];
            let mut tick = tokio::time::interval(Duration::from_secs(3));
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        let mut req = [0u8; 32];
                        req[..4].copy_from_slice(&[0x80, 0xd2, 0, 7]);
                        req[24..].copy_from_slice(&ntp_at(boot_now()).to_be_bytes());
                        if to.1 != 0 {
                            let _ = sock.send_to(&req, to).await;
                        }
                    }
                    // Frames are shown as they arrive, so the answers are only drained.
                    _ = sock.recv_from(&mut buf) => {}
                }
            }
        });
        Ok(port)
    }

    async fn mirror(&mut self, stream_id: u64) -> Option<Dictionary> {
        let (key, slot) = (self.key?, self.slot.as_mut()?);
        let listener = TcpListener::bind((self.local, 0)).await.ok()?;
        let port = listener.local_addr().ok()?.port();
        if !slot.announced {
            slot.announced = true;
            (self.shared.emit)(Event::Connected(self.name.clone()));
        }
        let (key, iv) = video_aes_key_iv(&key, stream_id);
        let (emit, peer) = (self.shared.emit.clone(), self.peer);
        self.media.spawn(async move {
            // Only the device that set the stream up may feed it.
            let data = loop {
                match listener.accept().await {
                    Ok((s, from)) if from.ip() == peer => break s,
                    Ok(_) => continue,
                    Err(_) => return,
                }
            };
            read_video(data, new_ctr(&key, &iv), emit).await;
        });
        Some(dict([("type", int(MIRROR)), ("dataPort", int(port))]))
    }

    /// `volume: -15.000000` in dB, -30 to 0, and -144 for mute.
    fn volume(&self, body: &[u8]) {
        let db = std::str::from_utf8(body)
            .ok()
            .and_then(|s| s.strip_prefix("volume: ")?.trim().parse::<f32>().ok());
        if let Some(db) = db.filter(|db| db.is_finite()) {
            let gain = if db <= -144.0 {
                0.0
            } else {
                10f32.powf(db.min(0.0) / 20.0)
            };
            (self.shared.emit)(Event::Volume(gain));
        }
    }

    /// Returns the data and control ports. The control channel carries only clock sync and
    /// resends, which are drained: a lost packet is 11 ms of silence.
    async fn audio(&mut self) -> Option<Dictionary> {
        let mut ports = [0u16; 2];
        let mut audio = Some(crate::audio::Audio::new(
            &self.key?,
            &self.iv.unwrap_or_default(),
        ));
        for port in &mut ports {
            let sock = UdpSocket::bind((self.local, 0)).await.ok()?;
            *port = sock.local_addr().ok()?.port();
            let (mut audio, emit, peer) = (audio.take(), self.shared.emit.clone(), self.peer);
            self.media.spawn(async move {
                let mut buf = [0u8; 4096];
                loop {
                    // Errors here are Windows reporting ICMP noise or an oversized datagram.
                    let Ok((n, from)) = sock.recv_from(&mut buf).await else {
                        tokio::task::yield_now().await;
                        continue;
                    };
                    if from.ip() != peer {
                        continue;
                    }
                    if let Some(pcm) = audio.as_mut().and_then(|a| a.packet(&buf[..n])) {
                        emit(Event::Audio(pcm));
                    }
                }
            });
        }
        Some(dict([
            ("type", int(AUDIO)),
            ("dataPort", int(ports[0])),
            ("controlPort", int(ports[1])),
        ]))
    }

    /// `streams: [{type: 96}]` stops only the sound; anything else ends the mirroring.
    fn teardown(&mut self, body: &[u8]) -> Reply {
        let audio_only = plist::from_bytes::<Dictionary>(body)
            .ok()
            .and_then(|d| d.get("streams")?.as_array().cloned())
            .is_some_and(|a| {
                a.iter().all(|s| {
                    s.as_dictionary()
                        .and_then(|d| d.get("type")?.as_unsigned_integer())
                        == Some(AUDIO)
                })
            });
        self.done = !audio_only;
        Reply::ok()
    }
}

/// The mirroring data channel: 128-byte header, payload; only video is encrypted, with one
/// keystream running across frames.
async fn read_video(mut data: TcpStream, mut cipher: Ctr, emit: Emit) {
    let mut header = [0u8; 128];
    loop {
        if data.read_exact(&mut header).await.is_err() {
            return;
        }
        let size = u32::from_le_bytes(header[..4].try_into().expect("4 bytes")) as usize;
        if size > MAX_PACKET {
            return;
        }
        let mut payload = vec![0; size];
        if data.read_exact(&mut payload).await.is_err() {
            return;
        }
        match header[4] {
            0 => {
                cipher.apply_keystream(&mut payload);
                emit(Event::Frame {
                    keyframe: header[5] == 0x10,
                    data: payload,
                });
            }
            // `avcC` starts with version 1; HEVC (`hvc1`) is not announced and not handled.
            1 if payload.first() == Some(&1) => emit(Event::Config(payload)),
            _ => {}
        }
    }
}
