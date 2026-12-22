# Architecture

Cargo workspace (`crates/*` plus `app/src-tauri`), Rust 2021, GPL-3.0-or-later. Small crates, one job each.

## Crate map

| Crate | Job | Unsafe |
|---|---|---|
| `lorikeet-discovery` | mDNS browse of `_airplay._tcp`, TXT parsing, merge by `deviceid` into one `Receiver` | forbidden |
| `lorikeet-wire` | RTSP/HTTP request/response codec, binary plist validation, TLV8 | forbidden |
| `lorikeet-pairing` | HAP pair-setup (PIN) and pair-verify; `Credentials`; `KeyringStore` (Windows Credential Manager) | forbidden |
| `lorikeet-fairplay` | FairPlay SAP handshake, isolated in this one crate | none used |
| `lorikeet-airplay` | The sender session: control channel, SETUP/RECORD, mirror and audio streams, timing responder, key derivation. Feature `testing` adds a fake receiver | forbidden |
| `lorikeet-capture` | Windows.Graphics.Capture for monitors and windows; monitor and window lists; cursor switch | yes (Win32/D3D) |
| `lorikeet-encode` | H.264 via Media Foundation: hardware MFT first, Microsoft software MFT fallback; letterboxing | yes |
| `lorikeet-audio` | WASAPI loopback, downmix, resample to 44.1 kHz stereo, ALAC encoder | yes |
| `lorikeet-cli` | The `lorikeet` binary and `mirror`, the capture-to-session pipeline both front ends use | none |
| `app/src-tauri` | Tauri 2 tray app: `Controller` state machine, settings, commands; `app/src` is the Svelte UI | some (registry, windows) |

## Data flow

```
Capturer (WGC, BGRA D3D11 textures, one device)
   │ mpsc<Frame>
   ▼
Encoder (GPU: BGRA→NV12 + letterbox, H.264 Main, CBR, no B-frames, IDR every 2 s)
   │ AVCC access units
   ▼                                   WASAPI loopback ─ resample ─ PcmChunk
Session::send_video ──TCP──►                          │ ALAC frames of 352 samples
Session::send_audio ──UDP RTP──► Apple TV ◄───────────┘
   ▲ control: RTSP over HAP-encrypted TCP, /feedback every 2 s, timing responder on UDP
```

`mirror_notify` in `lorikeet-cli` runs the loop:

- Idle desktops yield no capture frames, so the last frame is re-encoded at least once a second. Audio only is the same path with a black frame.
- Keyframes at connect and every 2 s. A video write slower than 50 ms lowers the bitrate (floor 1000 kbit/s); it recovers after 5 s.
- Loopback delivers nothing during silence, so silence is inserted when audio runs 100 ms behind. Buffered audio beyond 0.5 s is dropped rather than drifting.
- `Controls` (atomics) carry pause and volume; pause repeats the last frame and mutes. A `NewSource` channel swaps the capture stream live; sources must live on the encoder's D3D11 device, and other sizes are letterboxed.

## Receiving

`lorikeet-receiver` is the other direction: mDNS announcement, an RTSP server (legacy pair-verify, FairPlay v3, SETUP), NTP timing and the AES-CTR H.264 data channel. The app (`src-tauri/src/receive.rs`) passes the access units unchanged to a second window (`Viewer.svelte`), where WebView2's WebCodecs decodes them. To try the window without an iPhone: `cargo run -p lorikeet-receiver --example fake_iphone -- <port>` (`lorikeet list` shows the port).

## State machine (app)

`Controller` in `app/src-tauri/src/lib.rs` is generic over a `Backend` trait (discover, paired, pair, mirror), so tests run it against fakes. States, emitted as the `mirror-state` event:

```
idle ──start──► connecting ──► streaming ──stop──► idle
                    │  ▲            │
              needs-pin│            └─ receiver/source lost ─► error:<message> ─► (next start)
                    └──┘ PIN typed (a wrong PIN ends in error:Wrong PIN)
```

A generation counter is bumped on every start and stop so a finished stale task cannot overwrite the state. Events go through a forwarder thread so a slow callback (tray icon) never holds the state lock. `mirror-info` carries what is shared and the configured fps and bitrate.

## Threading

- Tokio runtime for the session, discovery and the pipeline; UDP/TCP tasks (heartbeat, `/feedback`, timing, events) are owned by the session and aborted when it drops.
- Capture runs on WinRT callbacks and pushes frames into a channel. Encoding uses an asynchronous hardware MFT; the shared D3D11 immediate context is multithread-protected.
- Audio loopback has its own thread.
- Tauri commands are async; the settings/state lock is a plain mutex held only briefly.

## Error handling

- Network input never panics: wire decoders return `Err`, bodies are capped at 16 MiB, headers are bounded, bplists are validated (depth and node count) before parsing. Fuzz targets exist for wire, discovery, fairplay and the AVCC check.
- A vanished receiver is detected in about 4 s (`/feedback` every 2 s with a 2 s deadline) and ends the session with `Disconnected`; the CLI exits with code 2.
- Stop works while connecting: dropping a half-built session closes the connection.
- Credentials are saved only after a successful pair-verify, and a save may replace an entry only for the same receiver key (otherwise `forget` first). A receiver that no longer knows us surfaces as "pairing no longer accepted; pair again"; on `NotPaired` the GUI drops its stored copy so the next click asks for a PIN.
- Settings are written to a temp file and renamed over the target.
