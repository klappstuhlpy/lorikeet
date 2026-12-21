<p align="center"><img src="logo_cyan.png" width="160" alt="Lorikeet logo"></p>

# Lorikeet

Open-source (GPL-3.0-or-later) Windows app, written in Rust, that mirrors your screen to an Apple TV over AirPlay. It makes no network connections other than to the devices you choose, and has no telemetry.

**Status:** early. Mirroring has been tested against one device, an Apple TV 4K on tvOS 27.2.1. Other targets are planned but untested; see [docs/compatibility.md](docs/compatibility.md). The tray app (`app/`) has not yet been hardware-verified.

## Build and run

Needs Rust, Node, and a GPU video encoder.

```
cd app && npm ci && npm run build && cd ..   # first: the workspace needs app/dist
cargo build --workspace
cargo test --workspace
cd app && npx tauri build   # installer
```

## License

GPL-3.0-or-later, see [LICENSE](LICENSE). Parts are derived from RustPlay, doubletake and the playfair lineage; see [NOTICE](NOTICE).
