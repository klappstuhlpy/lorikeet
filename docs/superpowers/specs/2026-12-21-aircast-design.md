# AirCast: design and plan (DRAFT, not yet approved)

Name is a placeholder. "AirCast" already exists as a bridge project (ains/aircast, AirPlay-to-Chromecast), so pick another name before release.

## 1. Intent

Open-source Windows app that **sends** the PC screen (and audio) to TVs and receivers: Apple TV and AirPlay TVs, Chromecast / Google TV, DLNA renderers, and Miracast displays. Modern replacement for AirParrot 3 (closed, paid, dated). Free for everyone.

Goals: one-click mirror from tray; mirror full screen, single window or region; system audio; low latency; hardware encode; no telemetry.
Non-goals (v1): receiver mode (AirShow and UxPlay already do that); macOS/Linux ports; phone apps.
Anti-goals: becoming unmaintainable protocol soup; shipping Apple proprietary blobs in the repo; a heavy Electron app.

## 2. Research findings (verified via GitHub API / web, Dec 2026)

**AirShow (zitlem/AirShow)** is a *receiver* (C++/Qt6/GStreamer, GPL-3, 42 stars): AirPlay via UxPlay, Cast, Miracast-over-infrastructure, DLNA. Not a sender. It has a `sender/` folder (Flutter project; I did not inspect it). Useful to us as a **free test receiver** on a second PC, and as a reference for mDNS and Cast receiver handling.

**Existing open senders (closest prior art):**

| Project | Lang | License | Notes |
|---|---|---|---|
| omarroth/doubletake | Go | LGPL-3 | AirPlay sender, Windows/macOS/Linux, ~196 stars, active (Nov 2026). Most complete. Has docs/compatibility.md. |
| alvarilloo/rustplay | Rust | GPL-3 | Windows AirPlay send + receive, 30 stars, self-declared vibe-coded. Pure-Rust crypto, MFT H.264, WASAPI. Good architecture reference. |
| nored/airfry | Rust | other | Linux AirPlay sender, FairPlay ported from doubletake. |
| muammar/mkchromecast | Python | custom | Chromecast/DLNA via media-URL streaming (not true mirroring, high latency). |
| home-assistant-libs/pychromecast | Python | MIT | Cast control protocol client. |
| postlund/pyatv | Python | MIT | Best-documented Apple TV/AirPlay protocol client. |

**Specs and docs (no official public whitepapers for AirPlay; all are reverse-engineered):**
- AirPlay (1/legacy): openairplay.github.io/airplay-spec (unofficial, self-declared incomplete).
- AirPlay 2: openairplay/airplay2-receiver (Python), openairplay2 (Rust crate with protocol notes), pyatv docs. Pairing is HomeKit-style: SRP, Curve25519, Ed25519, ChaCha20-Poly1305, binary plists.
- Google Cast: **Chromium Open Screen** (chromium.googlesource.com/openscreen) is the real thing: `cast/docs/protocol_flow.md`, `cast/protocol/streaming_session_protocol.md` (OFFER/ANSWER, RTP streaming). CASTV2 control = protobuf `cast_channel.proto` over TLS port 8009. Open Screen ships receiver + sender-side streaming code (BSD). The Chrome mirroring *app* and some Cast APIs are closed-spec; reference sender in repo only loops a file.
- Miracast: Wi-Fi Display spec v2.1 (Wi-Fi Alliance, gated), Microsoft MS-MICE / MS-WFDPE open specs. Miracast sends need Wi-Fi Direct + OS driver stack. Microsoft warns it may remove custom Miracast stacks. **A third-party Miracast sender is not realistic on Windows.**
- DLNA/UPnP: public UPnP AVTransport/RenderingControl specs (UPnP Forum / OCF). Easy.

## 3. Key decisions (my calls, you can overrule)

1. **Language: Rust core + Tauri 2 UI (Svelte/TS).** Why: Rust has proven Windows AirPlay-sender prior art (RustPlay), memory-safe parsing of hostile network input, good `windows` crate for Graphics.Capture, D3D11, Media Foundation, WASAPI. Tauri gives a modern small tray-first UI vs Electron bloat. Rejected: Go (doubletake is great but cgo/GStreamer packaging on Windows and weaker UI story); C++/Qt (what AirShow did; heavier, more footguns).
2. **Capture/encode:** Windows.Graphics.Capture (screen, window, region) into D3D11 NV12 textures, Media Foundation hardware H.264 encoder (NVENC/QSV/AMF via MFT) with x264-free software fallback. Audio: WASAPI loopback, encode AAC-ELD/ALAC (AirPlay), AAC/Opus (Cast). No FFmpeg/GStreamer dependency if avoidable. *Calls to verify in spike: low-latency MFT settings per vendor.*
3. **Architecture:** `core` crates: `capture`, `encode`, `discovery` (mDNS + SSDP, via `mdns-sd`), and one crate per protocol behind a single `Sink` trait (needed since 3+ real implementations): `airplay`, `cast`, `dlna`. Miracast is a thin `os-handoff` (open Win+K Connect, `ms-settings-connectabledevices:devicediscovery`).
4. **Protocol order by value/risk:**
   - P1 **AirPlay mirroring** (Apple TV, Macs, most modern smart TVs, UxPlay/AirShow receivers). Port protocol from doubletake/RustPlay under license rules.
   - P1 **DLNA + Cast "Default Media Receiver" via HTTP stream (fMP4/HLS-LL)**: no proprietary parts, works on almost anything, but 1-5 s latency. Good for video/slides, not for interactive use. Ships first as safety net.
   - P2 **Cast native mirroring** via Open Screen streaming protocol (low latency, ~200 ms). Highest uncertainty: receiver app/launch IDs and auth for the Chrome mirroring receiver must be proven in a spike.
   - P3 **Miracast**: OS handoff only.
   - Later: extended desktop (needs a virtual display driver, e.g. IddCx-based open-source driver), media-file casting, hotkeys, multi-target.
5. **License: GPL-3.0** (compatible with RustPlay/UxPlay-derived code; doubletake LGPL-3 can be combined). Decide before first commit.

## 4. Risks (read these)

- **FairPlay.** Modern Apple TV mirroring requires Apple's proprietary FairPlay SAP handshake. Existing projects reimplement it by reverse engineering (airfry keeps Apple's blob out of the repo). This is a legal gray area (US DMCA 1201, EU interoperability rules differ). Plan: isolate it in one module, do not ship Apple binaries, get your explicit decision before we write it. Not legal advice.
- **No official specs**, Apple can change behavior per tvOS release. Need a device test matrix and a compatibility doc.
- **Cast mirroring** may hinge on closed pieces; fallback is the HTTP-stream path.
- **Windows firewall / mDNS**: Bonjour not guaranteed; use own mDNS (AirShow does the same) with Windows DNS-SD as an option.
- Realtime video: A/V sync (NTP-style clock for AirPlay), jitter, congestion adaptation.

## 5. Plan

- **M0 Spikes (de-risk, throwaway):** (a) capture to hardware-encoded H.264 file, measure latency; (b) mDNS discovery lists real devices; (c) send H.264 to AirShow/UxPlay on a second machine using doubletake protocol as reference; (d) Cast Default Media Receiver plays our HTTP stream; (e) read Open Screen sender code and decide feasibility of native Cast.
- **M1 Skeleton:** Cargo workspace, Tauri tray app, device list UI, `Sink` trait, CI (GitHub Actions, Windows runner), tests with recorded protocol fixtures.
- **M2 DLNA + Cast media-stream mirroring** (first usable release, no proprietary code).
- **M3 AirPlay mirroring + audio**, pairing store, PIN dialog.
- **M4 Window/region capture, audio device choice, quality presets, auto bitrate.**
- **M5 Native Cast mirroring** (if spike M0e succeeds).
- **M6 Polish:** installer (MSIX/winget), signed builds, docs, compatibility matrix, name/branding. Extended-desktop as stretch.

Testing: unit tests on parsers/crypto against golden vectors; integration against AirShow/UxPlay receivers (loopback or second PC); manual matrix on real TVs.

## 5b. Decisions from user (2026-12-21)

- **Primary target: Apple TV** (AirPlay mirroring first; DLNA/Cast demoted to later plans).
- Rust + Tauri 2, GPL-3.0 confirmed.
- Repo stays **local only** (no remote, no publishing) until user says so.
- Build on public work: port protocol from doubletake (LGPL-3) and rustplay (GPL-3), both derived from UxPlay (GPL) and community reverse engineering. Reference copies live in `research/` (gitignored). **No decompiling of AirParrot or any other commercial binary**: EULA/copyright risk and unnecessary. Protocol gaps are closed by packet capture against the user's own Apple TV.
- FairPlay: proceed, isolated in crate `lorikeet-fairplay`, no Apple binaries or keys shipped.
- Working name: **Lorikeet** (a small colorful parrot, nod to the AirParrot category). Check trademark/crates.io before release; crate prefix `lorikeet-` is a find-and-replace away.
- Caveat on reference code: doubletake's author states most of it was written by LLMs and says not to use it in security-sensitive settings; rustplay says the same. Treat as reference, verify against real devices, fuzz our parsers.

## 6. Open questions for you (answered above; kept for history)

1. Which target devices do you actually own (Apple TV? Chromecast? which TV brand)? Decides spike order.
2. FairPlay stance: OK to implement via clean reverse-engineered approach, or AirPlay without it (limits to non-FairPlay receivers like UxPlay/AirShow and some TVs)?
3. Keep GPL-3 and Tauri/Rust, or prefer something else?
