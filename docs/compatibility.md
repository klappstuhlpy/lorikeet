# Compatibility

| Target | Version | Result | Notes |
|---|---|---|---|
| Apple TV 4K | tvOS 27.2.1 | Works | Pair-verify, FairPlay, ChaCha20-Poly1305 video, ALAC audio; about 1 s latency |
| Other Apple TV models / tvOS versions | - | Untested | |
| AirShow, UxPlay (AirPlay receivers) | - | Untested | Planned targets, not yet tried |
| DLNA, Cast, Miracast | - | Not implemented | Later plans |

## Known issues

- About 1 s end-to-end latency.
- Video is capped at 1080p.
- Extend desktop only with a third-party virtual display driver (see usage).
- The tray GUI has not been hardware-verified; the CLI path is what was tested.
- The installer has not been tried on a clean Windows VM (tray, firewall prompt unverified).
