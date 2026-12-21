alac_sine_352.bin: 352 stereo frames (440 Hz L amp 16000, 659.25 Hz R amp 12000) encoded by
the compressed ALAC encoder ported from research/doubletake/internal/airplay/alac_compressed.go
(via research/rustplay alac_encoder.rs). The Go reference tests contain no golden byte vector
(only the verbatim header prefix `200012000002c0`, checked in tests/audio.rs); this file is a
regression fixture frozen from the port, whose header/layout matches the reference tests.
