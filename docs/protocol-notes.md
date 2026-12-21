# Protocol notes

What Lorikeet does on the wire when mirroring to an Apple TV. AirPlay has no public specification; this is community reverse-engineering knowledge, as implemented in `crates/lorikeet-airplay`, `-pairing`, `-fairplay` and `-wire`, and checked against one Apple TV 4K on tvOS 27.2.1. Other receivers may differ. The code credits its sources in [NOTICE](../NOTICE). No Apple secrets are listed here.

## Discovery

mDNS browse of `_airplay._tcp`. TXT keys used: `deviceid` (the stable id), `features` (two 32-bit hex halves, combined to 64 bits), `model`, `flags`. Records with the same `deviceid` are merged, IPv4 first. Relevant feature bits: 14 FairPlay, 59 `streamConnections` in audio SETUP, and 38/43/46/48 ("CoreUtils pairing and encryption", all tvOS 17+ Apple TVs).

## Control connection

One TCP connection to the receiver's port. Requests are RTSP-style (`SETUP`, `RECORD`, `TEARDOWN`) or HTTP-style (`POST /pair-setup`, `/pair-verify`, `/fp-setup`, `/feedback`), `User-Agent: AirPlay/935.7.1`. After pair-verify the stream is HAP-encrypted: plaintext is cut into chunks of at most 1024 bytes, each sent as `LE16 length || ChaCha20-Poly1305 ciphertext || tag`, the length as associated data, nonce = 4 zero bytes then a LE64 counter per direction. Bodies are TLV8 or binary plist.

## Pairing (HAP)

Headers: `X-Apple-HKP: 5` (screen capture; falls back once to 3 if the receiver refuses), `X-Apple-Client-ID`, `X-Apple-PD: 1` on verify. `POST /pair-pin-start` makes the TV show a PIN.

**Pair-setup (first time, PIN):** SRP-6a, 3072-bit group, SHA-512, user `Pair-Setup`, password = PIN.

1. M1 method 0 -> M2 salt and server key.
2. M3 client key and proof -> M4 server proof (wrong PIN: error 2).
3. M5 encrypted: controller id, Ed25519 public key, signature, plus the ACL `{"com.apple.ScreenCapture": true}` (needed for HKP 5) -> M6 the receiver's id, key and signature.

Both sides derive keys with HKDF-SHA512 from the SRP key (labels `Pair-Setup-Encrypt-*`, `Pair-Setup-Controller-Sign-*`, `Pair-Setup-Accessory-Sign-*`). What is stored: our Ed25519 key pair, the receiver's public key and ids.

**Pair-verify (every session):** X25519 key exchange; each side signs its key pair with its Ed25519 long-term key; messages M1 to M4 with ChaCha20-Poly1305 (`Pair-Verify-Encrypt-*`). Result: a shared secret that keys the control channel (`Control-Salt`, `Control-Write/Read-Encryption-Key`) and, on tvOS 17+, the media streams. A receiver that forgot us answers M4 with error 2.

## FairPlay

On receivers with feature 14, after pair-verify: `POST /fp-setup` message 1, reply, message 3, reply. Its output wraps the stream keys (`ekey`) used in the SETUP below. The implementation lives only in `lorikeet-fairplay` and follows the published open-source ports; see [NOTICE](../NOTICE).

## SETUP order

1. Control SETUP: session keys, `timingProtocol` NTP, our `timingPort`. If this is rejected (400/405/406/415/455/501) the sender retries once in the older "media first" order.
2. RECORD, before the media SETUPs on CoreUtils receivers, after them otherwise.
3. Screen-audio SETUP: type 96, ALAC, 44.1 kHz, 352 samples per frame, with the stream key and, on feature 59, a `streamConnections` dictionary. The reply gives the receiver's data and control UDP ports.
4. Video SETUP: type 110, `latencyMs`, `timestampInfo`, `shk`/`shiv`. The reply gives `dataPort`; the sender opens a TCP connection to it. The reply may also announce an event port.
5. Running: video on TCP, audio on UDP, `/feedback` every 2 s, heartbeat packets on the video channel, answers to the receiver's timing requests, TEARDOWN at the end.

## Video stream

TCP to `dataPort`. Each packet is a 128-byte header then a payload.

| Offset | Content |
|---|---|
| 0..4 | payload size, little endian (tag included) |
| 4 | type: 0 video, 1 codec config (avcC), 2 heartbeat |
| 5 | 0x10 on a keyframe |
| 6..8 | option: `0x16 0x01` codec config, `0x1e 0x00` heartbeat |
| 8..16 | timestamp, 32.32 fixed point, little endian |
| 16.., 40.., 56.. | codec config only: encoded width and height as f32 LE, in three places |

Codec config (avcC with SPS/PPS) is sent first and again when it changes; it is not encrypted. Video payloads are H.264 Main profile access units with 4-byte big-endian NAL length prefixes. Heartbeats are sent every second so a static desktop keeps the session alive.

**Cipher (tvOS 17+):** ChaCha20-Poly1305. Key = HKDF-SHA512 over the pair-verify shared secret, salt `DataStream-Salt<streamID>`, info `DataStream-Output-Encryption-Key`. Nonce = 4 zero bytes then a LE64 packet counter that counts video packets only; the 128-byte header is the associated data; the 16-byte tag is appended to the payload. Older receivers use AES-128-CTR with key and IV from `SHA-512("AirPlayStreamKey<id>" or "AirPlayStreamIV<id>" || shk)[..16]`, one keystream running across frames. That path is covered by tests against a fake receiver only.

## Audio stream

ALAC frames of 352 stereo samples at 44.1 kHz, one RTP packet each (version 2, payload type 0x60, SSRC 0), payload sealed with ChaCha20-Poly1305 (the 8 header bytes after the first 4 as associated data; the tag and the 8-byte counter follow the payload), over UDP to the receiver's data port. Once a second a 20-byte time-announce packet (`0xD4`) goes to the control port, linking the RTP clock to the network clock. Screen audio is only set up on CoreUtils receivers.

## Timing

The receiver sends 32-byte NTP-style requests (`0x80 0xD2`) to our `timingPort`; we reply `0xD3` with the origin time echoed and our monotonic clock plus the NTP epoch offset (2 208 988 800 s) as receive and transmit times. Video timestamps use the same clock without the epoch offset.

## Unknowns

- Behaviour of other tvOS versions, HomePods and third-party receivers.
- The AES-CTR video path and the non-FairPlay path have only run against the fake receiver.
- Details here were checked against code that its upstream authors describe as partly LLM-written; the Apple TV is the arbiter, and anything not verified there is listed above as such.
