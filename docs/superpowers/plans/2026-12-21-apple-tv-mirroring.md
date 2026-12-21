# Lorikeet: Apple TV Mirroring (Windows sender) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Windows tray app that mirrors the screen plus system audio to an Apple TV over AirPlay, with PIN pairing.

**Architecture:** Cargo workspace of small crates (discovery, wire codec, pairing, fairplay, airplay session, capture, encode, audio) behind one `lorikeet-cli` binary first, then a Tauri 2 tray UI on top. Protocol code is ported from the reference sources in `research/doubletake` (Go, `internal/airplay/`) and `research/rustplay` (Rust, `crates/tx`, `crates/core`), verified with golden vectors taken from their tests, then against a real Apple TV.

**Tech Stack:** Rust 2021 stable, `windows` crate (Graphics.Capture, D3D11, Media Foundation, WASAPI), `mdns-sd`, `tokio`, `srp`, `ed25519-dalek`, `x25519-dalek`, `chacha20poly1305`, `aes`, `plist`, `keyring`, Tauri 2 + Svelte/TS.

**Spec:** `docs/superpowers/specs/2026-12-21-aircast-design.md`

**Scope:** Apple TV only. DLNA, Cast, Miracast handoff and extended desktop get their own plans later.

## Global Constraints

- License GPL-3.0-or-later; every crate `license = "GPL-3.0-or-later"`.
- Repo local only, no remote, no publishing, no telemetry, no network traffic except AirPlay on the LAN.
- No Apple binaries or keys in the repo. FairPlay lives only in `crates/lorikeet-fairplay`.
- No decompiling of AirParrot or other commercial binaries; reference code is `research/` (gitignored).
- Crate prefix `lorikeet-`; Windows 10 1903+ x64 (Graphics.Capture floor). Stable Rust only.
- Parsers of network input must never panic (return `Err`); `#![forbid(unsafe_code)]` everywhere except `lorikeet-capture`, `lorikeet-encode`, `lorikeet-audio`.
- Target receivers: Apple TV 4K gen 2/3 (tvOS 17+) first, Apple TV HD, then AirShow/UxPlay as the free test receiver.

## Review Focus

1. Receiver disappears or sleeps mid-stream (cable pull, Apple TV standby): session ends cleanly in under 5 s, UI shows "disconnected", no hang.
2. Wrong or mistyped PIN: clear error, no stored credentials, retry allowed.
3. Capture size changes (window resize, monitor unplugged, DPI 150%, multi-monitor negative coordinates): stream continues at fitted size or stops with an error, never crashes the encoder.
4. Same Apple TV visible on several interfaces or IPv4+IPv6 (Wi-Fi + Ethernet, VPN): listed once, connects over a reachable address.
5. Hostile or malformed RTSP/plist/mDNS data: returns `Err`, no panic, no unbounded allocation (fuzz test).

---

## File Structure

```
Cargo.toml                      workspace
crates/lorikeet-discovery/      mDNS browse -> Receiver
crates/lorikeet-wire/           RTSP/HTTP codec, binary plist helpers, TLV8
crates/lorikeet-pairing/        HAP pair-setup (PIN) / pair-verify, credential store
crates/lorikeet-fairplay/       FairPlay SAP handshake (isolated)
crates/lorikeet-airplay/        session: SETUP/RECORD, keys, mirror + audio streams, timing
crates/lorikeet-capture/        Windows Graphics.Capture -> Frame
crates/lorikeet-encode/         Media Foundation H.264 encoder
crates/lorikeet-audio/          WASAPI loopback + encoder
crates/lorikeet-cli/            `lorikeet-cli list | pair | send`
app/                            Tauri 2 tray app (Task 11)
tests/fixtures/                 golden vectors, captured mDNS/RTSP samples
```

---

### Task 0: Workspace and local repo

**Files:** Create `Cargo.toml`, `.gitignore` (`target/`, `research/`), `LICENSE` (GPL-3 text), `README.md` (one paragraph), `crates/lorikeet-cli/src/main.rs`.

**Interfaces:** Produces: workspace with `members = ["crates/*"]`, resolver 2.

- [ ] **Step 1:** `git init` (no remote), add files above, binary prints `lorikeet 0.0.0` for `--version`.
- [ ] **Step 2:** Run `cargo build --workspace && cargo run -p lorikeet-cli -- --version`. Expected: prints `lorikeet 0.0.0`.
- [ ] **Step 3:** Commit `chore: workspace skeleton`.

### Task 1: Discovery

**Files:** Create `crates/lorikeet-discovery/src/lib.rs`; Test `crates/lorikeet-discovery/tests/parse.rs`, `tests/fixtures/appletv_txt.json`.

**Interfaces:** Produces:
```rust
pub struct Receiver { pub id: String, pub name: String, pub model: String, pub addrs: Vec<IpAddr>, pub port: u16, pub features: u64, pub requires_pin: bool }
pub fn parse_airplay_txt(name: &str, port: u16, addrs: &[IpAddr], txt: &HashMap<String,String>) -> Result<Receiver, DiscoveryError>
pub async fn discover(timeout: Duration) -> Result<Vec<Receiver>, DiscoveryError>   // browses _airplay._tcp
```

- [ ] **Step 1:** Failing tests: fixture of a real Apple TV TXT record (`deviceid`, `features=0x...,0x...`, `model=AppleTV11,1`, `flags`) parses to `features` combining both 32-bit halves, `model == "AppleTV11,1"`; two records with same `id` on different addrs merge into one `Receiver` with both addrs (Review Focus 4); TXT missing `deviceid` returns `Err`.
- [ ] **Step 2:** Run `cargo test -p lorikeet-discovery`; expected FAIL (not defined).
- [ ] **Step 3:** Implement with `mdns-sd`; merge by `deviceid`; prefer IPv4 first in `addrs`.
- [ ] **Step 4:** Tests pass. Manual: `lorikeet-cli list` prints the user's Apple TV.
- [ ] **Step 5:** Commit.

### Task 2: Wire codec (RTSP/HTTP, plist, TLV8)

**Files:** Create `crates/lorikeet-wire/src/{lib,rtsp,plist_util,tlv8}.rs`; Test `crates/lorikeet-wire/tests/{rtsp,tlv8,fuzz}.rs`.

**Interfaces:** Produces:
```rust
pub struct Request { pub method: String, pub uri: String, pub headers: Vec<(String,String)>, pub body: Vec<u8> }
pub struct Response { pub status: u16, pub headers: Vec<(String,String)>, pub body: Vec<u8> }
impl Request { pub fn encode(&self, cseq: u32) -> Vec<u8> }
pub fn decode_response(buf: &[u8]) -> Result<Option<(Response, usize)>, WireError>  // None = need more bytes
pub fn tlv8_encode(items: &[(u8, Vec<u8>)]) -> Vec<u8>
pub fn tlv8_decode(buf: &[u8]) -> Result<Vec<(u8, Vec<u8>)>, WireError>   // joins fragmented 255-byte values
```

- [ ] **Step 1:** Failing tests: encoding `SETUP rtsp://x/1 RTSP/1.0` includes `CSeq` and `Content-Length`; `decode_response` on half a response returns `Ok(None)`; TLV8 value of 600 bytes round-trips (fragmented); `Content-Length: 99999999999` returns `Err` (cap bodies at 16 MiB); property test with random bytes never panics.
- [ ] **Step 2:** Run; expect FAIL.
- [ ] **Step 3:** Implement by hand (no HTTP crate; RTSP is small), `plist` crate for binary plist.
- [ ] **Step 4:** Tests pass. Commit.

### Task 3: Pairing (PIN and transient) and credential store

**Files:** Create `crates/lorikeet-pairing/src/{lib,hap,store}.rs`; Test `crates/lorikeet-pairing/tests/{vectors,store}.rs`.

**Interfaces:** Consumes: `tlv8_*`, `Request/Response`, transport trait below. Produces:
```rust
pub trait Transport { async fn post(&mut self, path: &str, content_type: &str, body: Vec<u8>) -> Result<Vec<u8>, PairError>; }
pub struct Credentials { pub receiver_id: String, pub ltsk: [u8;32], pub ltpk: [u8;32], pub peer_ltpk: [u8;32] }
pub async fn pair_setup_pin<T: Transport>(t: &mut T, pin: &str, controller_id: &str) -> Result<Credentials, PairError>
pub async fn pair_verify<T: Transport>(t: &mut T, c: &Credentials) -> Result<SessionKeys, PairError>   // SessionKeys{ shared: [u8;32] , ... }
pub trait CredentialStore { fn load(&self, id:&str)->Option<Credentials>; fn save(&self, c:&Credentials); }
pub struct KeyringStore;   // Windows Credential Manager via `keyring`
```

- [ ] **Step 1:** Failing tests: (a) SRP-6a M1/M2 and HKDF outputs equal golden vectors extracted from `research/rustplay/crates/core/src/crypto` tests (copy vectors into `tests/fixtures/`); (b) `pair_setup_pin` against a scripted fake receiver returns `Err(PairError::BadPin)` on wrong PIN and saves nothing (Review Focus 2); (c) store round-trips through an in-memory impl.
- [ ] **Step 2:** Run; expect FAIL.
- [ ] **Step 3:** Port HAP flow from `research/rustplay/crates/tx/src/pairing.rs`; for tvOS 17+ cross-check against `research/doubletake/internal/airplay` pairing files; implement `KeyringStore`.
- [ ] **Step 4:** Tests pass. Commit.

### Task 4: FairPlay (isolated)

**Files:** Create `crates/lorikeet-fairplay/src/lib.rs` (+ internal modules as ported); Test `crates/lorikeet-fairplay/tests/vectors.rs`.

**Interfaces:** Produces:
```rust
pub struct FpSession { /* opaque */ }
pub fn fp_setup_phase1() -> (FpSession, Vec<u8>)                 // body for POST /fp-setup, message 1
pub fn fp_setup_phase2(s: &mut FpSession, reply1: &[u8]) -> Result<Vec<u8>, FpError>   // message 3
pub fn decrypt_stream_key(s: &FpSession, ekey: &[u8]) -> Result<[u8;16], FpError>
```
Gate: do not start until user reconfirms FairPlay stance in this session (spec section 4).

- [ ] **Step 1:** Failing tests: golden vectors from `research/doubletake/internal/airplay/fairplay_vectors_test.go` and `fairplay_streamkey_test.go` (same inputs, same bytes out); malformed reply of wrong length returns `Err`.
- [ ] **Step 2:** Run; expect FAIL.
- [ ] **Step 3:** Port from doubletake `fairplay_*.go` / rustplay playfair port; keep GPL headers and attribution of origin in file header.
- [ ] **Step 4:** Tests pass. Commit `feat(fairplay): SAP handshake port`.

### Task 5: AirPlay session and mirror stream

**Files:** Create `crates/lorikeet-airplay/src/{lib,session,keys,mirror_packet,timing}.rs`; Test `crates/lorikeet-airplay/tests/{mirror_packet,session}.rs`.

**Interfaces:** Consumes: Tasks 1-4. Produces:
```rust
pub struct VideoParams { pub width: u32, pub height: u32, pub fps: u32 }
pub struct Session { /* connected, paired, set up */ }
impl Session {
  pub async fn connect(r: &Receiver, creds: &Credentials, v: VideoParams) -> Result<Session, AirPlayError>;
  pub async fn send_codec_config(&mut self, avcc: &[u8]) -> Result<(), AirPlayError>;    // SPS/PPS
  pub async fn send_video(&mut self, nal_len_prefixed: &[u8], pts: Duration) -> Result<(), AirPlayError>;
  pub async fn closed(&self) -> AirPlayError;      // resolves when receiver drops
  pub async fn teardown(self) -> Result<(), AirPlayError>;
}
pub fn encode_mirror_packet(kind: PacketKind, ntp_ts: u64, payload: &[u8], cipher: &mut Ctr) -> Vec<u8>   // 128-byte header + encrypted payload
```

- [ ] **Step 1:** Failing tests: `encode_mirror_packet` header fields (payload size LE, kind, timestamp) and AES-CTR output equal bytes from a capture or from `research/doubletake` golden test; fake-receiver test: `connect` performs fp-setup, pair-verify, SETUP, RECORD in order; fake receiver closing the socket makes `closed()` resolve in under 5 s (Review Focus 1).
- [ ] **Step 2:** Run; expect FAIL.
- [ ] **Step 3:** Port flow from `research/doubletake/internal/airplay/client*.go` and `research/rustplay/crates/tx/src/{session,setup,mirror_setup,mirror,clock}.rs`; heartbeat and NTP-style timing responder included.
- [ ] **Step 4:** Tests pass. Manual: send a static test H.264 file to the Apple TV (see Task 9 harness) and see picture.
- [ ] **Step 5:** Commit.

### Task 6: Screen capture

**Files:** Create `crates/lorikeet-capture/src/lib.rs`; Test `crates/lorikeet-capture/tests/smoke.rs` (ignored in CI, runs on dev machine).

**Interfaces:** Produces:
```rust
pub enum Target { Monitor(usize), Window(isize /*HWND*/) }
pub struct Frame { pub texture: ID3D11Texture2D, pub width: u32, pub height: u32, pub pts: Duration }
pub struct Capturer;
impl Capturer { pub fn start(t: Target, fps: u32) -> Result<(Capturer, tokio::sync::mpsc::Receiver<Frame>), CaptureError>; pub fn stop(self); }
```

- [ ] **Step 1:** Test: capture primary monitor 2 s at 30 fps yields at least 40 frames with nonzero size and monotonic `pts`; test: resize signal produces frames with new size or `CaptureError::Resized` (Review Focus 3).
- [ ] **Step 2:** Run (`cargo test -p lorikeet-capture -- --ignored`); expect FAIL.
- [ ] **Step 3:** Implement with `Windows.Graphics.Capture` frame pool, recreate pool on size change, DPI-aware.
- [ ] **Step 4:** Passes. Commit.

### Task 7: H.264 encoder

**Files:** Create `crates/lorikeet-encode/src/lib.rs`; Test `crates/lorikeet-encode/tests/encode.rs`.

**Interfaces:** Consumes `Frame`. Produces:
```rust
pub struct EncoderConfig { pub width: u32, pub height: u32, pub fps: u32, pub bitrate_kbps: u32 }
pub struct Encoded { pub nals_avcc: Vec<u8>, pub is_keyframe: bool, pub pts: Duration }
pub struct Encoder;
impl Encoder { pub fn new(cfg: EncoderConfig) -> Result<Encoder, EncodeError>; pub fn avcc_config(&self) -> Vec<u8>; pub fn encode(&mut self, f: &Frame) -> Result<Vec<Encoded>, EncodeError>; pub fn request_keyframe(&mut self); pub fn set_bitrate(&mut self, kbps: u32); }
```

- [ ] **Step 1:** Failing tests: 90 synthetic frames at 1920x1080 produce a first keyframe, `avcc_config()` starts with `0x01` and contains SPS and PPS, output decodes (decode via Media Foundation decoder in the test) to 1920x1080; `request_keyframe` yields a keyframe within 2 frames; odd sizes (1366x768, 2561x1441) are rounded to even/aligned without error.
- [ ] **Step 2:** Run; expect FAIL.
- [ ] **Step 3:** Hardware MFT (`LowLatencyMode`, CBR, no B-frames), software MFT fallback with a logged warning; keyframe interval 2 s.
- [ ] **Step 4:** Passes. Commit.

### Task 8: System audio

**Files:** Create `crates/lorikeet-audio/src/lib.rs`; Test `crates/lorikeet-audio/tests/audio.rs`.

**Interfaces:** Produces: `pub fn start_loopback() -> Result<tokio::sync::mpsc::Receiver<PcmChunk>, AudioError>` (44.1 kHz stereo i16, `PcmChunk{ samples: Vec<i16>, pts: Duration }`), `pub fn encode_alac_frame(pcm: &[i16]) -> Vec<u8>` (352 samples/frame).

- [ ] **Step 1:** Failing tests: ALAC encode of a 352-sample sine matches golden bytes from `research/doubletake/internal/airplay/alac_test.go`; loopback returns resampled 44.1 kHz chunks (ignored test, dev machine).
- [ ] **Step 2:** Run; expect FAIL.
- [ ] **Step 3:** WASAPI shared-mode loopback; ALAC via the uncompressed-frame path used in `alac_compressed.go` reference. AAC-ELD deferred (needs FDK licensing review).
- [ ] **Step 4:** Passes. Commit. Audio RTP send in `lorikeet-airplay` is added to Task 5's `Session` as `send_audio(&mut self, alac: &[u8], pts: Duration)` in this task's commit.

### Task 9: CLI end-to-end

**Files:** Modify `crates/lorikeet-cli/src/main.rs`; Test `crates/lorikeet-cli/tests/e2e_fake.rs`.

**Interfaces:** Produces commands `list`, `pair <name|ip>`, `send <name|ip> [--monitor N] [--fps 30] [--bitrate 8000]`.

- [ ] **Step 1:** Failing test: `send` against the fake receiver from Task 5 delivers codec config then at least 30 video packets, and exits 0 on Ctrl-C-equivalent signal; receiver drop makes `send` exit with code 2 and message `receiver disconnected` (Review Focus 1).
- [ ] **Step 2:** Run; expect FAIL.
- [ ] **Step 3:** Wire capture -> encode -> `Session`; keyframe on connect and every 2 s; bitrate drop on send backlog.
- [ ] **Step 4:** Tests pass. **Manual acceptance:** `lorikeet-cli pair "Living Room"` then `send` shows the desktop on the user's Apple TV with audio; second run reuses stored credentials without PIN.
- [ ] **Step 5:** Commit `feat: end-to-end Apple TV mirroring`.

### Task 10: Hardening

**Files:** Create `crates/lorikeet-wire/fuzz/` (cargo-fuzz targets `rtsp`, `tlv8`, `plist`), `crates/lorikeet-discovery/fuzz/`.

- [ ] **Step 1:** Fuzz targets call the decoders from Tasks 1-2 on arbitrary bytes.
- [ ] **Step 2:** `cargo fuzz run rtsp -- -max_total_time=300` (nightly toolchain only for this step). Expected: no panics, no OOM.
- [ ] **Step 3:** Fix any finding with a regression test in the owning crate; commit.

### Task 11: Tauri tray UI

**Files:** Create `app/` (Tauri 2 + Svelte), `app/src-tauri/src/lib.rs`; Test `app/src-tauri/tests/commands.rs`.

**Interfaces:** Consumes crates above. Produces Tauri commands `list_receivers() -> Vec<ReceiverDto>`, `start_mirror(id: String, pin: Option<String>) -> Result<(), String>`, `stop_mirror()`, event `mirror-state` (`idle|connecting|needs-pin|streaming|error:<msg>`).

- [ ] **Step 1:** Failing tests: commands against fake backends: `start_mirror` without stored credentials emits `needs-pin`; wrong PIN emits `error:Wrong PIN` and allows retry; `stop_mirror` returns state to `idle`.
- [ ] **Step 2:** Run `cargo test -p app`; expect FAIL.
- [ ] **Step 3:** Tray icon (idle white, blue while mirroring), popup with device list, PIN dialog, monitor picker; dark/light follows system. Use `frontend-design` skill for the visual pass.
- [ ] **Step 4:** Tests pass; manual run on Windows 11.
- [ ] **Step 5:** Commit.

### Task 12: Packaging and compatibility doc

**Files:** Create `docs/compatibility.md`, `.github/workflows/ci.yml` (kept local until publishing), `app/src-tauri/tauri.conf.json` bundle settings.

- [ ] **Step 1:** `cargo tauri build` produces an installer; install on a clean Windows VM, tray appears, firewall prompt handled.
- [ ] **Step 2:** `docs/compatibility.md` table: Apple TV models/tvOS versions tested, AirShow/UxPlay result, known issues. Commit.

---

## Self-review

- Spec coverage: Apple TV priority (Tasks 1-9), Rust/Tauri (11), GPL (Global), FairPlay isolation (4), local-only (Global/0), risks: fuzz (10), compat matrix (12). Gaps by design: DLNA, Cast, Miracast, extended desktop = later plans.
- Types: `Receiver`, `Credentials`, `Session`, `Frame`, `Encoded`, `Transport` names are used consistently between tasks.
- Known uncertainty: exact tvOS 17+ pairing and mirror header details are taken from reference code that its authors call LLM-written; Task 5 manual check on real hardware is the arbiter, and a packet capture (Wireshark on the user's own Apple TV traffic) resolves disputes.
