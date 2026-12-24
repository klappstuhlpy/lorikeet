# Usage

Lorikeet 0.1.1 has been tried by its maintainer on one PC, one Apple TV 4K and an iPhone. Where a sentence comes from reading the code rather than from using it, it says so.

## Tray app

Lorikeet starts hidden in the system tray. Left-click the icon to open the popup above it; click again, or click elsewhere (see "Hide when I click elsewhere"), to close it. Right-click shows a menu with **Open Lorikeet** and **Quit Lorikeet**, which tears down a running session first. The tray icon is white when idle and cyan while streaming.

The popup has two tabs, **Send** (your screen to an Apple TV) and **Receive** (an iPhone or iPad to this PC).

**Header.** The logo is the status light: dim waves when idle, animated while connecting, fully lit while the TV shows the picture. Next to it: what is shared and a status line.

**Bottom bar.** Start or Stop; Pause/Resume (frozen picture, silent audio, session stays up); show mouse pointer; **Sound: Apple TV / PC**. Below it, a volume slider and mute for the sound on the TV.

**Sound** says where you hear it. **Apple TV** (default): the TV plays it and the PC's speakers are muted while streaming; Stop, Pause and Quit give them back. A PC you had muted yourself stays muted. **PC**: the PC plays it and the TV is silent. If Lorikeet crashes or is killed while streaming, or the muted device is unplugged and Lorikeet closes before it returns, unmute it by hand.

**Share** (what to send)

| Row | Meaning |
|---|---|
| Display N | A whole monitor, with its resolution. |
| Application | Expands a list of open top-level windows. Minimised windows are listed but disabled. Tool windows, hidden or untitled windows and Lorikeet itself are not listed. |
| Audio only | System sound with a black picture. |
| Extend desktop | The TV is a second screen. Needs the driver, see below. |
| Media file… | Plays one video or audio file on the TV. |

Changing the source while streaming switches inside the same AirPlay session. If the new source cannot be captured, the old one keeps running and the reason is shown. If a shared window is closed or a display is unplugged, the session ends with a message. A chosen window is not remembered across restarts (window handles are not stable); Lorikeet falls back to Display 1.

**Devices** (where to send): Apple TVs found by mDNS, each marked Paired, Needs PIN, or Connected. The refresh button rescans. Choosing an unpaired TV makes it show a PIN; type the 4 digits and press Pair. If the TV asks again, the dialog says so, enter the new code. Pairing succeeds once, then later starts need no PIN.

While streaming, the bottom bar shows the configured fps and bitrate (targets, not measurements). The settings button is at the top right.

## Playing a media file

Pick **Media file…**, choose a file, press Start (or pick it while streaming). The TV shows the file, not your desktop, and you can keep using the PC. Pause pauses the file. It plays once and stays on its last picture; there is no seek bar. The file's sound needs **Sound** set to Apple TV; the PC is not muted for a file. Which formats play depends on the codecs Windows has (MP4 with H.264 and AAC always works).

## Extending the desktop

The TV becomes a second screen instead of a copy.

1. Install the driver, one of two ways: leave **Install the virtual display driver** ticked in the setup program (`.exe` installer), or click **Extend desktop** then **Install driver** in the popup. Windows asks for administrator rights.
2. Pick **Extend desktop** and press Start. A 1920x1080 screen appears to the right of your others; move windows there. It disappears when you stop or switch source.

The driver is the open-source [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver) 26.12.3 (third party, MIT, signed by SignPath Foundation). Remove it under Settings, or say yes when uninstalling Lorikeet. While it is installed, other programs on your PC can reconfigure it, as the driver allows that without administrator rights.

Tried on one PC only. If your screens act up, remove the driver under Settings, or uninstall "Virtual Display Driver" in Device Manager under Display adapters.

## Receiving from an iPhone or iPad

1. Open the **Receive** tab and switch **Receive from iPhone and iPad** on. It is off by default and stays on across restarts until you switch it off.
2. If Windows asks about the firewall, allow Lorikeet on private networks.
3. On the iPhone or iPad, open Control Center, tap **Screen Mirroring** and choose this PC's name.
4. A window opens with the picture. Double-click or press F for full screen, Esc to leave it. Closing the window, or **Disconnect**, ends the mirroring.

Sound plays on this PC and follows the phone's volume buttons. Limits: one device at a time, H.264 only, and videos from apps that refuse screen mirroring stay black. There is no PIN: while it is on, anyone on your network can mirror to this PC. Connections from outside the local network are refused.

## Settings

All settings are saved to `settings.json` in the app config folder (Tauri's `app_config_dir`, identifier `dev.lorikeet.app`). A missing, damaged or other-version file means defaults; values are clamped on load.

| Setting | Values (default) | When it applies |
|---|---|---|
| Quality | `low` 720p, `balanced` 1080p (default), `high` 1080p at a higher bitrate | next start |
| Frames per second | 30 (default) or 60 | next start |
| Bitrate | Auto (default) or manual 1000 to 50000 kbit/s | next start |
| Sound | Apple TV (default) or PC | live |
| Show mouse pointer | on | live |
| Volume / mute | 100 / off | live |
| Remember last source and device | on (a remembered window is never restored) | |
| Language | System (default), English, Deutsch | live |
| Receive from iPhone and iPad | off (Receive tab) | live |
| Theme | System (default), Light, Dark | live |
| Accent colour | cyan, green, violet, coral, amber | live |
| Spacing | Comfortable (default), Compact | live |
| Hide when I click elsewhere | on | live |
| Start with Windows | off; writes `HKCU\...\Run\Lorikeet` | live |
| Animations | on (UI motion) | |

Auto bitrate is 4000, 8000 or 16000 kbit/s for low, balanced, high, times 1.5 at 60 fps. Both 1080p presets send 1920x1080; sources of another shape are letterboxed.

Note: an MSI uninstall does not remove the "Start with Windows" entry. Turn it off before uninstalling.

## Command line

`lorikeet` is the CLI binary (`cargo build --release -p lorikeet-cli`, then `target/release/lorikeet.exe`).

```
usage: lorikeet [-v] <command>
  list                                     show AirPlay receivers on the network
  pair <name|ip>                           pair with a receiver (enter the PIN shown on the TV)
  send <name|ip> [--monitor N] [--fps 30] [--bitrate 8000]
                                           mirror a monitor (and system audio) until Ctrl-C
  --version
  -v / LORIKEET_LOG=1 (or =trace)          print every handshake step to stderr (no secrets)
  LORIKEET_ALAC=verbatim                   send uncompressed ALAC (audio bring-up switch)
```

- **Target.** `<name|ip>` is matched against the receiver's name or device id (case-insensitive) or one of its IP addresses. If nothing matches, the error lists what was found.
- **list.** Four tab-separated columns: name, model, addresses, port. Discovery listens for 4 s.
- **pair.** Asks for the PIN on the TV; three attempts. A successful pair replaces any stored entry for that TV.
- **send.** `--monitor` is zero-based (default 0); `--fps` default 30, at most 60; `--bitrate` in kbit/s, default 8000. Output is scaled to fit 1920x1080 keeping the aspect ratio. If system audio cannot be opened, silence is sent.
- **Exit codes.** 0 stopped by you, 2 the TV went away, 1 anything else.

Example (neutral values):

```
> lorikeet list
Living Room	AppleTV11,1	192.0.2.10	7000
> lorikeet pair "Living Room"
Enter the 4-digit PIN shown on the TV: <type it>
Paired with Living Room. Run: lorikeet send "Living Room"
> lorikeet send 192.0.2.10
```
