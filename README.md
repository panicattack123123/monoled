# monoled

Minimalist monochrome Windows 11 controller for Bluetooth LE RGB strips (`ELK-BLEDOM` / `ELK-BLEDDM` / Lotus Lantern) — perceptual Oklab background Ambilight, WASAPI loopback FFT music sync, LED white-balance calibration, power automation, and built-in 1-click SHA-256 auto-updates.

[![Download](https://img.shields.io/badge/Download-Latest_.exe-FAFAFA?style=flat-square&labelColor=09090B)](https://github.com/panicattack123123/monoled/releases/latest)
[![monohub](https://img.shields.io/badge/Install_via-monohub-18181B?style=flat-square&labelColor=09090B)](https://github.com/panicattack123123/monohub/releases/latest)
[![Platform](https://img.shields.io/badge/Platform-Windows_11-18181B?style=flat-square&labelColor=09090B)](https://panicattack123123.github.io/mono/)
[![License](https://img.shields.io/badge/License-MIT-18181B?style=flat-square&labelColor=09090B)](LICENSE)

![monoled screenshot](assets/screenshot.png)

![monoled Ambilight and Music Sync](assets/screenshot_sync.png)

## Features

- **Native WinRT Bluetooth LE**: Persistent low-latency GATT connection with automatic reconnect & full state restoration (power, brightness, color/mode), live connection error diagnostics, coalesced ~24 Hz color streaming, multi-strip sync, and per-strip RGB channel order remapping (`RGB`, `RBG`, `GRB`, `GBR`, `BRG`, `BGR`).
- **Safe Read-Only BLE Discovery**: Scans nearby Bluetooth LE devices with signal strength (`dBm`) and `LOTUS / ELK` detection without sending any commands until you explicitly click **Blink** or **Add** — never interferes with other LED strips in the same apartment.
- **Ambilight (Oklab Background Screen Sync)**: Ultra-fast native Win32 GDI `HALFTONE` area-averaged sampling (`<0.5 ms/frame`, zero FPS drop) with perceptual `K = 6` Oklab background clustering (`Background`, `Dominant`, `Vivid`, `Balanced`), spatial smoothness HUD/icon rejection, winner hysteresis, `dt`-based smoothing with scene-cut acceleration, 7 capture zones, monitor selection, geometric 21:9 letterbox / 4:3 pillarbox bar cropping (preserving dark interior scenes), automatic Windows taskbar skip outside fullscreen, natural dark-scene dimming, and full-precision `f32` LED gamma correction.
- **LED White Balance Calibration**: Per-channel `R / G / B` gain calibration with one-click presets (`1:1`, `5050 LED`, `Warm`) and an **All modes** toggle to fix greenish/bluish diode tint on 5050 RGB strips across Ambilight, Light, Kelvin, Presets, Effects, and Music Sync.
- **Music Sync (WASAPI Loopback FFT)**: Captures system audio directly from Windows output (no microphone or virtual cable needed) with a 1024-point Radix-2 FFT splitting bass / mid / treble bands, adaptive auto-gain (AGC), automatic playback-device switch tracking, asymmetric attack/release smoothing, and 3 visual modes (`Bass Pulse`, `RGB Spectrum`, `Neon Beat`).
- **Color, Temperature & Effects**: High-DPI HSV color wheel, HEX/RGB inputs, warm-to-cool white temperature (`1800K–9000K`), custom saved presets, 6 silky software animations (`Aurora`, `Breathing`, `Silk Rainbow`, `Fireplace`, `Deep Ocean`, `Synthwave`), and all 22 built-in Lotus Lantern hardware modes.
- **System Power Automation, Sleep Timer & Hotkeys**: Automatically turns off strips on Windows lock (`Win+L`), monitor power-off, sleep, or shutdown and restores them on wake/unlock; sleep countdown auto-off; bilingual English/Russian UI (auto-detected from Windows language with instant live switcher); individually toggleable conflict-free global hotkeys (`Ctrl+Alt+L` power, `Ctrl+Alt+Shift+L` popup, `Ctrl+Alt+Up/Down` brightness, `Ctrl+Alt+E` Ambilight, `Ctrl+Alt+B` music sync); silent GitHub update checker; single-instance guard; `--minimized` launch flag; and Windows autostart toggle.

## Download

Grab the portable single-file executable for Windows 10/11 from [Releases](https://github.com/panicattack123123/monoled/releases/latest).

## Build from Source

Requires Rust (`x86_64-pc-windows-gnu` recommended so `windres` embeds the Windows icon and `VERSIONINFO` resource via `build.rs`; if `windres` is absent, the build still succeeds without embedded resources).

```powershell
cargo build --release
```

The compiled binary will be at `target/release/monoled.exe`.

## Data Storage & Privacy

100% local with zero telemetry. Configuration, saved strips, and custom presets are stored under:

- `%LOCALAPPDATA%\monoled\config.json`

## Notes

- Designed for Windows 10/11 with a Bluetooth LE adapter.
- Compatible with standard `0xFFF0` / `0xFFF3` Lotus Lantern controllers (`ELK-BLEDOM`, `ELK-BLEDDM`, `ELK-BLEDOB`, `MELK-*`, `LEDBLE`).
- Most BLE LED controllers accept only one active connection at a time — close *Lotus Lantern* on your phone before scanning or connecting from Windows.
- Supports English and Russian UI (auto-detected from Windows language on first launch, with instant switching in Settings).

## mono suite

Part of a minimalist monochrome Windows utility suite:

- **[monobar](https://github.com/panicattack123123/monobar)** — Quick-bar for clipboard history, inline calculator, notes, and timers
- **[monomix](https://github.com/panicattack123123/monomix)** — Per-app audio mixer, `Alt+Wheel` volume control, native OSD, and voice ducking
- **[monotrack](https://github.com/panicattack123123/monotrack)** — Screen-time & activity tracker with smart media AFK bypass
- **[monoled](https://github.com/panicattack123123/monoled)** — Bluetooth LE LED strip controller with Ambilight screen sync and WASAPI FFT music sync
- **[monovpn](https://github.com/panicattack123123/monovpn)** — Minimalist sing-box VPN client (VLESS/Reality, TUN & System Proxy)

## License

[MIT](LICENSE)

---

<sub>Made with love & Antigravity.</sub>
