<p align="center"><img src="logo_cyan.png" width="160" alt="Lorikeet logo"></p>

<h1 align="center">Lorikeet</h1>

<p align="center">Mirror your Windows screen, one window, or just the sound to an Apple TV,<br>
or mirror an iPhone or iPad to your PC. <a href="README.de.md">Deutsch</a><br>
Free, open source, no account, no telemetry.</p>

> **Status: early, pre-release.**
> - **Verified on hardware:** the command-line tool against one Apple TV 4K on tvOS 27.2.1: PIN pairing, FairPlay, ChaCha20-Poly1305 video, ALAC audio, about 1 s latency.
> - **Not yet run on hardware or CI:** the tray app (displays, application windows, audio only, pause, volume, settings), the installers, and the GitHub Actions workflow. The code and its tests are there; nobody has used the GUI against a real TV yet.
> - **Receiving from iPhone/iPad:** the picture works on real hardware; sound has only automated tests so far.
> - **Media files and Extend Desktop:** new, not yet tried against a real TV (the bundled display driver has never been installed by Lorikeet yet).
> - **Planned only:** DLNA, Google Cast, Miracast handoff.
>
> Nothing is published yet; the repository is local. See [docs/compatibility.md](docs/compatibility.md).

Lorikeet is a GPL-3.0-or-later alternative to AirParrot, written in Rust with a Tauri 2 and Svelte tray app.

## Features

| Works (CLI verified on an Apple TV 4K) | Written, GUI not yet tried on a TV | Planned |
|---|---|---|
| Find Apple TVs on the LAN (mDNS) | Tray popup: pick a display, an application window, or audio only | DLNA |
| PIN pairing, credentials kept in Windows Credential Manager | Switch source while streaming, without reconnecting | Google Cast |
| Mirror a monitor at up to 1080p, 30 or 60 fps | Pause, volume, mute, mouse pointer on/off | Miracast handoff |
| System audio (WASAPI loopback, ALAC) | Quality presets, manual bitrate, theme, accent, start with Windows | |
| Hardware H.264 encode (GPU), software fallback | English and German UI ([translating](docs/translating.md)) | |
| | Receive screen mirroring from iPhone and iPad (picture and sound) | |
| | Play a media file on the TV | |
| | Extend the desktop (bundled, optional display driver) | |

60 fps and the 16 Mbit/s "high" preset have not been tried on a TV either.

## Screenshots

_Coming once the GUI has been run on real hardware._

## Install

There is no release yet. Build the installers yourself ([below](#build-from-source)): `npx tauri build` produces an NSIS `.exe` and an `.msi` (built, never installed on a clean machine).

Requirements as far as the code is concerned:

- Windows 10 version 1903 or later, 64-bit (Windows.Graphics.Capture).
- A GPU with a Media Foundation H.264 encoder (NVIDIA, Intel, AMD) is preferred. Without one Lorikeet falls back to the Microsoft software encoder, which has not been measured for speed.
- PC and Apple TV on the same network, with multicast DNS allowed.
- Firewall: Windows may ask to allow Lorikeet on the first run. Allow it on private networks. Discovery uses mDNS (UDP 5353) and the session opens UDP ports for timing and audio. This prompt has not been observed yet.

## Quick start

### Tray app

1. Start Lorikeet. It lives in the system tray; left-click the icon to open the popup.
2. Under **Devices**, pick your Apple TV. First time: enter the 4-digit PIN the TV shows.
3. Under **Share**, pick a display, an application, or Audio only, then press **Start**.

The other way round: open the **Receive** tab, switch it on, and pick the PC under Screen Mirroring on your iPhone.

Details: [docs/usage.md](docs/usage.md).

### Command line

```
lorikeet list
lorikeet pair "Living Room"
lorikeet send "Living Room" --monitor 0 --fps 30 --bitrate 8000
```

`list` prints name, model, addresses and port of each receiver. `pair` asks for the PIN on the TV. `send` mirrors monitor N (counting from 0) plus system audio until Ctrl-C. A name or IP (for example `192.0.2.10`) both work. Add `-v` or set `LORIKEET_LOG=1` for handshake logs without secrets. Full reference in [docs/usage.md](docs/usage.md#command-line).

## Build from source

Needs Rust (stable, MSVC target), Node.js with npm, and Windows 10/11 with a GPU video encoder for real use.

```
cd app
npm ci
npm run build      # must come first: the Tauri crate needs app/dist
cd ..
cargo build --release --workspace   # target/release/lorikeet.exe is the CLI
cargo test --workspace
cd app && npx tauri build           # installers
```

More in [docs/development.md](docs/development.md).

## How it works

```
 capture ──► encode ──► AirPlay session ──► Apple TV
 Windows.Graphics   Media Foundation   pair-verify, FairPlay,   H.264 over TCP (ChaCha20-Poly1305)
 .Capture (D3D11)   H.264 on the GPU   SETUP, RECORD            ALAC audio over UDP RTP
 WASAPI loopback ─► ALAC ─────────────┘
```

Frames stay on the GPU until they are encoded. Every source is letterboxed into one fixed picture size, which is why the source can change mid-stream without the TV noticing. More in [docs/architecture.md](docs/architecture.md) and [docs/protocol-notes.md](docs/protocol-notes.md).

## Privacy and security

- Pairing credentials are stored in the Windows Credential Manager (service `lorikeet`), one entry per TV. Settings are a small JSON file in the app config folder and contain no secrets.
- No telemetry, no update check, no analytics. The only traffic is mDNS discovery, the AirPlay connection to the TV you choose and, only while Receive is on, incoming connections from your local network. This is by design and checked by searching the sources and manifests for HTTP clients and updater plugins (none); it is not independently audited.
- Network parsers return errors instead of panicking and have fuzz targets. The protocol code is largely derived from projects whose authors say it was LLM-written; treat Lorikeet as unreviewed software.
- PINs and keys are not logged.

## FAQ

**Does it need Bonjour or iTunes?** No, discovery is built in.

**Why is there about a second of delay?** Measured at about 1 s end to end on the tested Apple TV; the breakdown has not been analysed yet and reducing it is on the list. Fine for slides and video, not for games.

**Can it mirror protected (DRM/HDCP) video?** Windows usually shows such windows black. That is the OS, not Lorikeet.

**Does it work with an AirPlay TV or a Mac as receiver?** Untested. Only an Apple TV 4K was tried.

**Where is my pairing stored, and how do I remove it?** Credential Manager, entry `lorikeet`. Delete it there or re-run `lorikeet pair`. See [docs/troubleshooting.md](docs/troubleshooting.md).

## Roadmap

1. Run the GUI, installer and CI on real machines; fix what turns up. Add screenshots.
2. Try receiving on more iPhone and iPad models.
3. Test more Apple TV models, and AirShow/UxPlay as receivers.
4. Later, each its own plan: DLNA, Google Cast, Miracast handoff.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/development.md](docs/development.md).

## License and credits

GPL-3.0-or-later, see [LICENSE](LICENSE). Parts are derived from RustPlay, doubletake and the playfair/UxPlay lineage; their notices are in [NOTICE](NOTICE).

## Legal note

AirPlay and FairPlay are proprietary Apple protocols. Lorikeet speaks them from community reverse engineering; it ships no Apple binaries or keys, and no commercial software was decompiled. Laws on interoperability and reverse engineering differ by country; this is not legal advice. Lorikeet is not affiliated with, endorsed by or sponsored by Apple Inc. Apple, Apple TV, AirPlay, FairPlay and tvOS are trademarks of Apple Inc. Windows is a trademark of Microsoft. AirParrot is a product of its respective owner and is named only for comparison.
