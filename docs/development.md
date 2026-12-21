<p align="center">
  <img src="images/logo.svg" width="64" alt="Unwired logo">
</p>

<h1 align="center">Developing Unwired</h1>

<p align="center">
  Command line, measurement tools, building and the repository layout.<br>
  <a href="../README.md">Overview</a> · <a href="guide.md">Guide</a> · <b>Development</b>
</p>

---

- [Command line](#command-line)
- [Measurement and diagnostics](#measurement-and-diagnostics)
- [Build](#build)
- [Layout](#layout)

## Command line

`unwired.exe --help` lists every option. Useful ones:

| Option | What it does |
|---|---|
| `--console` | Text mode with per-second stats (`dev\run_bridge_console.bat`) |
| `--minimized` | Start in the tray |
| `--pair` | Pair a controller without the window |
| `--gain X` | Haptics strength (1.0 = same as a cable) |
| `--no-speaker` | Don't send sound to the controller speaker |
| `--trace` | Record what a game sends to the controller (`logs\trace\`) |
| `--debug` | Verbose log |
| `--no-elevate` | Don't ask for administrator rights |

## Measurement and diagnostics

Unwired has its own measurement tools. They time the controller's motion sensor against the signal sent to it,
so the numbers are the whole path: Windows, the bridge, Bluetooth and the controller.

| Option | What it measures |
|---|---|
| `--haptics-ab` | Haptics latency and loss for several bridge profiles, side by side |
| `--triggers` | How fast adaptive trigger effects are applied (round trip) |
| `--measure <label>` | A haptics recording (controller accelerometer and the PC mic), to compare two setups with `dev\haptics_compare.py` |
| `--suite` | Goes through the bridge modes one by one with haptic ticks, a chime and the controller mic; report in `logs\suite\` |
| `--record-game [s]` | Records a game's haptics for later comparison |

`dev\` has launchers for these, plus a game trace (`trace_bt.bat`) and a USB capture of a real wired DualSense
(`trace_usb.bat`, needs USBPcap). `scripts\diag_usb.ps1` checks how Windows sees the dongle.

When the dongle stops answering, Unwired writes the last seconds of its traffic to
`logs\dongle_drop_<time>.txt` and adds a line to `logs\dongle_drops.txt` (see the
[guide](guide.md#files-and-logs)).

## Build

You need [Rust](https://rustup.rs) (stable, MSVC), the Visual Studio C++ build tools and CMake
(for the static Opus build).

```powershell
git clone https://github.com/cosm1cus/unwired.git
cd unwired\rust
cargo test
cargo build --release
copy target\release\unwired.exe ..
```

The installer is built with the Tauri CLI (needs Node.js and `THIRD-PARTY-NOTICES.html` from
[cargo-about](https://github.com/EmbarkStudios/cargo-about) in the repository root):

```powershell
cargo about generate --fail about.hbs -o ..\THIRD-PARTY-NOTICES.html
npx @tauri-apps/cli@2 build --config tauri.installer.json --bundles nsis
```

A `v*` tag builds the installer and the portable zip in GitHub Actions and publishes a release
(`.github/workflows/release.yml`).

## Layout

| Path | What's there |
|---|---|
| `rust/src/` | The app: Bluetooth stack (`dongle`, `hci`, `host`, `keys`), the controller bridge (`bridge`, `multi`, `ds5`, `opus`), USB/IP server (`usbip`), Xbox mode (`xbox`), DSU (`dsu`), PC control (`pcmode`), measurements (`measure`) |
| `ui/app/` | The window (plain HTML, CSS and JS in Tauri 2); open `index.html` in a browser to see it with demo data (`?page=settings`, `?tab=motion`, `?pair` pick a screen) |
| `scripts/`, `*.bat` | Setup, autostart and diagnostics |
| `rust/tauri.installer.json`, `rust/nsis/` | Installer settings and hooks |
| `dev/` | Measurement and test launchers |
| `docs/` | This page, the [guide](guide.md) and the README images |
