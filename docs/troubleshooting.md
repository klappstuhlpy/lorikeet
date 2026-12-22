# Troubleshooting

Start with the CLI, it prints more: `lorikeet -v send "Living Room"` (or `LORIKEET_LOG=1`; `trace` for more) logs every handshake step to stderr without secrets. Several entries below are expected causes from reading the code and common AirPlay behaviour, not reports from real users; the project has only been run against one Apple TV.

## The Apple TV is not found

- PC and TV must be on the same subnet. Guest Wi-Fi, VLANs, VPNs and some mesh routers block multicast DNS.
- The TV must be on (not deep standby) and AirPlay enabled (tvOS Settings, AirPlay and HomeKit).
- Allow Lorikeet through the Windows firewall on private networks; mDNS uses UDP 5353. Check that the network profile is "Private".
- Discovery lasts 4 s in the CLI. Run `lorikeet list` again, or press refresh in the popup.
- Use the IP instead of the name: `lorikeet send 192.0.2.10` still needs the TV to be discovered, so if `list` shows nothing the problem is the network, not the name.
- Two TVs with the same name: the first match wins. Rename one, or use its device id.

## Wrong PIN, or pairing fails

- The PIN changes every time the TV shows it. Type the one on screen now. The CLI allows three attempts, each with a fresh PIN.
- If the TV shows no PIN, check that nothing else is mirroring to it, then retry.
- Pairing errors other than a wrong PIN are printed as `pairing failed: ...`; run with `-v`.

## "pairing no longer accepted; pair again" / not paired

The TV forgot this PC (reset, or removed under its AirPlay settings), or the stored credentials were lost.

- CLI: run `lorikeet pair "Living Room"` again. It replaces the stored entry.
- GUI: on `NotPaired` the app drops its stored copy, so the next click asks for a PIN. If the error says `Unauthenticated` instead, the TV rejected the key; remove the entry in Windows Credential Manager (Windows Credentials, generic, `lorikeet`) and pair again. This recovery path is code-reviewed, not exercised on a TV.

## Black screen on the TV

- The TV shows black if the source is black: "Audio only" sends a black picture on purpose.
- Windows protects DRM/HDCP content (some streaming apps, protected video) and delivers black for it. That cannot be worked around from Lorikeet; share a display without such content.
- A window that is minimised captures nothing; restore it.
- Static screens produce few capture frames; Lorikeet re-sends the last one every second. A frozen picture while Paused is expected.
- Hardware encoder missing or broken: the CLI prints a warning and uses the software encoder, which can be slow. Update the GPU driver.
- Run `lorikeet -v send ...` and check that `session established` and `video data channel connected` appear.

## Latency, stutter

- About 1 s of delay was measured on the tested Apple TV and is currently normal.
- Stutter: lower Quality or the bitrate in Settings, or use 30 instead of 60 fps. Wi-Fi is the usual culprit; wired PC or TV helps. The sender lowers its bitrate itself when sending backs up, and raises it again after 5 s.
- Quality, fps and bitrate changes apply at the next start.

## No sound, or the TV is muted

- Lorikeet sends what Windows plays through the default output device (WASAPI loopback). If nothing plays, silence is sent.
- If no audio device could be opened, the CLI says `no system audio (...); sending silence`.
- Check "Share audio" and the volume slider in the popup; volume is applied inside Lorikeet, so the TV's own volume is a separate control.
- Check the TV or its connected speakers are not muted.
- Audio is only set up on tvOS 17+ style receivers.

## The popup does not open or closes at once

- Left-click the tray icon (it may sit in the hidden-icons overflow). If it closes when you click elsewhere, that is "Hide when I click elsewhere" in Settings.
- The tray icon is white when idle and can be hard to see on a light taskbar (known).

## Receiver disconnected

The TV went to sleep, left the network, or ended the session. Lorikeet notices within about 4 s. The CLI exits with code 2; in the popup, pick the device again.

## The iPhone does not list this PC, or cannot connect

These causes are expected from the code; receiving has not been tried with a real iPhone yet.

- **Receive** must be on, and the phone and PC on the same network (not a guest Wi-Fi).
- Windows Firewall must allow Lorikeet on private networks, and the network must be set to private.
- If the picture stays black or the phone gives up after a few seconds, run Lorikeet again and note what the Receive tab says.

## Still stuck

Open an issue (once the project is public) with the `-v` log, Windows version, GPU, Apple TV model and tvOS version. Remove IP addresses and device ids first.
