# Development

## Layout

```
Cargo.toml            workspace: crates/*, app/src-tauri
crates/lorikeet-*/    one crate each, see architecture.md; tests in tests/, fuzz targets in fuzz/
app/                  Tauri 2 + Svelte 5 + Vite + TypeScript
  src/                UI (App.svelte, SettingsView.svelte, types.ts mirrors the serde types)
  src-tauri/          Rust side: lib.rs (Controller), shell.rs (real backend, tray), settings.rs
docs/                 these docs; docs/superpowers/ holds the design spec and plans
research/             local reference copies of other projects (gitignored, not part of the repo)
```

## Toolchains

- Rust stable with the MSVC target on Windows 10/11 (capture, encode and audio use Win32/WinRT APIs, so the workspace builds on Windows only).
- Node.js and npm for `app/`.
- Nightly Rust and `cargo-fuzz`, only for fuzzing (Linux, as CI does).

## Build

`app/src-tauri` needs the built frontend (`app/dist`, gitignored) at compile time, so on a fresh clone:

```
cd app && npm ci && npm run build && cd ..
cargo build --workspace
```

Installer: `cd app && npx tauri build` (NSIS and MSI). Dev loop for the UI: `cd app && npx tauri dev`.

## Tests

```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

At the last full run: 149 passed, 0 failed, 10 ignored. Ignored tests need a desktop session, an audio endpoint, or the real Credential Manager and are run by hand:

```
cargo test -p lorikeet-capture -- --ignored --nocapture
cargo test -p lorikeet-audio -- --ignored
cargo test -p lorikeet-pairing -- --ignored
cargo test -p lorikeet-cli -- --ignored
```

What the tests use:

- Golden vectors from the upstream projects (pairing, FairPlay, ALAC) in `tests/fixtures` and `tests/vectors.rs`.
- Parser tests with synthetic receiver records. Do not commit real device identifiers; use `192.0.2.x` and invented ids.
- The Tauri `Controller` against fake backends (`app/src-tauri/tests/commands.rs`).
- UI is not covered by automated tests; it was checked in a headless browser with mocked commands.

## The fake receiver

`lorikeet-airplay` has a feature `testing` that provides `FakeReceiver` (`lorikeet_airplay::testing`): a receiver on 127.0.0.1 that does pair-verify with its own key, encrypted control, `/fp-setup` (well-formed replies, no real FairPlay), SETUP, RECORD, `/feedback`, TEARDOWN, events and timing, and decrypts what the sender sends with the announced keys. It is a library, not a binary: use it from a test, as `crates/lorikeet-airplay/tests/session.rs` and `crates/lorikeet-cli/tests/e2e_fake.rs` do:

```rust
let fake = FakeReceiver::start(FakeOptions { /* core_utils, reject_setup, ... */ ..Default::default() }).await;
```

It does not implement PIN pair-setup (it answers HAP error 1), so pairing is tested against scripted transports in `lorikeet-pairing`. For manual tests against a real receiver without a TV, the plan names AirShow or UxPlay on a second PC; that has not been tried.

## Fuzzing

Targets (each fuzz crate has its own `[workspace]`):

| Crate | Targets |
|---|---|
| `lorikeet-wire` | `rtsp`, `tlv8`, `plist` |
| `lorikeet-discovery` | `txt` |
| `lorikeet-fairplay` | `fairplay` |
| `lorikeet-airplay` | `avcc` |

```
cd crates/lorikeet-wire
cargo +nightly fuzz run rtsp -- -max_total_time=300
```

CI only compiles the targets. Long fuzz runs have not been done yet.

## CI

`.github/workflows/ci.yml`: a Windows job (npm ci and build, `cargo fmt --check`, clippy with `-D warnings`, `cargo test --workspace`) and an Ubuntu job that builds every fuzz target. Hosted runners have no GPU, so CI skips the `lorikeet-encode` tests; run `cargo test --workspace` on a real PC before a release.

## Conventions

- Parsers of network input return `Err`, never panic; add a regression test with every fix.
- `#![forbid(unsafe_code)]` stays on the protocol crates. Unsafe is for Win32/D3D calls, with a `// SAFETY:` comment.
- FairPlay stays inside `lorikeet-fairplay`.
- Shortcuts with a known ceiling are marked with a `ponytail:` comment.
- Logs never contain PINs, keys or request bodies.
