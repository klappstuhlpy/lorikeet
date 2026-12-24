# Audio output while mirroring: Apple TV or PC

**Why:** sound plays on both the PC and the TV while mirroring. It should play in one place.

## Approaches

- **Mute the default Windows render device while streaming (chosen).** Small, uses the `windows`
  crate already in the tree. Risk: on some devices the loopback goes silent too.
- Virtual audio device as default output. Needs another driver.
- Mute individual app sessions. Loopback records after session volume, so the TV gets nothing.

## Design

- No new setting. `share_audio` (default `true`) means "sound goes to Apple TV"; `false` means
  "sound stays on the PC". The bottom bar button and the Settings row are relabelled
  **Sound: Apple TV / PC** (en, de). Switches live.
- The PC is muted only while streaming, not paused, `share_audio` is on, and the source is not a
  media file.
- On Stop, Pause, disconnect, source change to a file, switching to PC, or Quit, the previous
  mute state is restored. A PC that was already muted stays muted.
- TV volume and TV mute are unchanged. TV mute does not unmute the PC.

## Non-goals

- Restoring the mute state after a crash or a killed process.
- Following a default-device change mid-stream.

## Check before building

On the target PC, confirm the loopback still carries sound while the endpoint is muted. If it
does not, stop and rethink.
