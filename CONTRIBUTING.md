# Contributing

Thanks for helping. Lorikeet is GPL-3.0-or-later; by contributing you agree your work is released under it. There is no CLA and no sign-off requirement.

## Before you start

- Read [docs/development.md](docs/development.md) for the build (frontend first, then cargo), tests and fuzzing.
- Open an issue before large changes. New protocols (Cast, DLNA, Miracast) and Extend Desktop each get their own plan first.
- Run `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` before sending anything.

## Rules

- **No decompiling or disassembling commercial software** (AirParrot, Apple apps or any other). Protocol knowledge comes from public sources, existing open-source projects and packet captures of your own devices.
- **No Apple binaries, keys, firmware or extracted proprietary data** in the repository, in fixtures, or in issues. FairPlay code stays in `lorikeet-fairplay`.
- **Respect upstream licences.** Code ported from other projects keeps its notices and gets an entry in [NOTICE](NOTICE). Do not paste code whose licence is not GPL-3-compatible.
- **No real identifiers.** Use `192.0.2.x` and made-up device names and ids in tests, docs and bug reports.
- **Parsers never panic** on network input; add a test for each bug fixed.
- **No telemetry**, ever, and no new network traffic other than to the user's chosen device.
- **Be honest in docs.** State what was verified on hardware and what was not.

## Style

Small commits with a clear message (`feat(scope): ...`, `fix(scope): ...`). Keep diffs focused; add a test with a fix. UI strings are English for now; translation work follows [the i18n plan](docs/superpowers/plans/2026-12-21-i18n.md).
