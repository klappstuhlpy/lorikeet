# Latency

What decides how far the TV is behind the PC, how to measure it, and what to tune.

## How it works

Every video frame and audio packet carries the time it should be played: **its capture time on this PC plus a fixed latency**. The receiver syncs to this PC's clock and holds each frame until then. Capture, encoding and the network have to fit in that latency. If they take longer, frames arrive late and the picture can stutter; if they are faster, the rest is waiting time.

Video and audio use the same clock. The TV adds its own decoding and picture processing on top, which Lorikeet cannot see.

If the network cannot keep up, Lorikeet skips to the newest frame instead of queueing old ones, and lowers the bitrate when sending one frame takes longer than 50 ms.

## Settings

Environment variables, read when a session starts. The app and the command line use the same defaults.

| Variable | Default | Range | Effect |
|---|---|---|---|
| `LORIKEET_VIDEO_LATENCY_MS` | 100 | 20 to 2000 | Capture to picture. Lower is faster; too low stutters. |
| `LORIKEET_AUDIO_LATENCY_MS` | 170 | 50 to 2000 | Capture to sound. Too low drops out or goes silent. |
| `LORIKEET_GOP_SECS` | 2 | 1 to 60 | Time between full pictures (keyframes). Higher means fewer traffic bursts, but a slower recovery if the picture breaks. |

Values out of range are clamped; anything that is not a whole number means the default. `--fps 60` also helps a little: a change waits up to 17 ms for the next frame instead of 33 ms.

## The log line

`lorikeet -v send <name>` prints this about every 5 seconds:

```
latency p50/p95 ms: capture 1.5/4.9, encode 4.1/5.7, send 3.3/5.4, total 9.4/14.1 (budget 100); 140 frames, 0 late, 0 replaced, 0 waiting; 7504 kbit/s, biggest frame 153 KB
```

| Field | Meaning |
|---|---|
| p50/p95 | Median, and the value 95 % of frames stay under |
| capture | From the screen to the pipeline |
| encode | Colour conversion, scaling and H.264 |
| send | Handing the frame to the network. High values mean the network is the bottleneck. |
| total | All of the above |
| budget | The video latency in use |
| late | Frames already past their time when handed to the network. One after connecting or resuming is normal. |
| replaced | Frames skipped because a newer one had arrived |
| waiting | How often a newer frame was already waiting when one was done. At most one ever waits. |
| biggest frame | Usually a keyframe |

The line ends at this PC's network socket. It does not include the time on the network or in the TV, so 0 late does not prove that frames arrive in time.

## Measuring the real delay

1. Build: `cargo build --release -p lorikeet-cli`. The program is `target\release\lorikeet.exe`.
2. Open a stopwatch with milliseconds on the PC, large, on the monitor you mirror. Put the TV in game mode if it has one.
3. Run `lorikeet -v send "<name>"` and wait 10 seconds.
4. Film the PC monitor and the TV in one shot with a phone, in slow motion (120 or 240 fps) if possible, for 10 seconds.
5. Step through the video. The delay is the PC's time minus the TV's time. Note five values and take the median.
6. Play a video with speech. Note whether lips and sound match and whether there are dropouts.
7. Move windows around for a minute. Note any stutter. Keep the log.

Stop, connect again and repeat step 5 once: the delay should be about the same each time and must not depend on how long connecting took.

## What to try, in this order

Change one thing at a time. In PowerShell, `$env:LORIKEET_VIDEO_LATENCY_MS = 75` applies to programs started from that window, the app included; `Remove-Item Env:LORIKEET_VIDEO_LATENCY_MS` undoes it.

1. Run with the defaults.
2. **Stutter or a frozen picture:** `LORIKEET_VIDEO_LATENCY_MS=200`. If that helps, try 150. If `send` or `late` is high, lower `--bitrate` or use a cable.
3. **Smooth, but you want it faster:** `LORIKEET_VIDEO_LATENCY_MS=75`, then 50.
4. **Sound behind the picture:** `LORIKEET_AUDIO_LATENCY_MS=120`, then 85. **Dropouts or no sound:** 250.
5. **Short hitches every 2 seconds:** `LORIKEET_GOP_SECS=10`.

If the delay does not follow `LORIKEET_VIDEO_LATENCY_MS` (try 100 against 500), the receiver is buffering by itself. Please report that with the log.
