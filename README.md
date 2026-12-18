<p align="center">
  <img src="docs/images/logo.svg" width="96" alt="Unwired logo">
</p>

<h1 align="center">Unwired</h1>

<p align="center">
  <b>Play with a wireless PS5 controller on Windows as if it were plugged in.</b><br>
  Adaptive triggers, HD haptics, the speaker, headset jack and mic, all over Bluetooth.
</p>

<p align="center">
  <a href="https://github.com/cosm1cus/unwired/actions/workflows/ci.yml"><img src="https://github.com/cosm1cus/unwired/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/cosm1cus/unwired/releases/latest"><img src="https://img.shields.io/github/v/release/cosm1cus/unwired?color=8b5cf6" alt="Latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-8b5cf6" alt="MIT license"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%2F%2011%20x64-27272a?logo=windows&logoColor=white" alt="Windows 10 / 11 x64">
  <img src="https://img.shields.io/badge/Rust-2024-27272a?logo=rust&logoColor=white" alt="Rust 2024">
  <img src="https://img.shields.io/badge/Tauri-2-27272a?logo=tauri&logoColor=white" alt="Tauri 2">
  <a href="https://ko-fi.com/cosm1cus"><img src="https://img.shields.io/badge/Ko--fi-support-7c3aed?logo=kofi&logoColor=white" alt="Support on Ko-fi"></a>
</p>

<p align="center">
  <img src="docs/images/controllers.png" width="860" alt="Unwired with a connected controller: live triggers, sticks and readouts around a line drawing">
</p>

## Why

Over Bluetooth, Windows games only get the basics from a DualSense: buttons, sticks and simple rumble.
Adaptive triggers mostly work only in games that talk Bluetooth to the controller themselves, and HD haptics,
the speaker and the mic don't work at all, because games send those as USB audio.

Unwired runs its own Bluetooth stack on a separate USB dongle and shows Windows a **virtual wired
DualSense** (through [usbip-win2](https://github.com/vadimgrn/usbip-win2)). Games see a cable and send
everything they would send over USB; Unwired carries it to the controller over the air.

## Highlights

- **Everything a cable gives.** Adaptive triggers, HD haptics, lightbar and player LEDs, the controller
  speaker, headset jack and microphone, motion and touchpad. No per-game setup, no Steam Input needed.
- **Haptics close to a cable.** About 2 ms behind a cable, and the default *Authentic* character keeps
  textures as strong as they are on USB (see [Measured](#measured)).
- **Adaptive latency.** Haptics run with the shortest buffer while only haptics are playing, and switch to
  a safer one when the speaker or mic is in use.
- **Up to four controllers**, each on its own virtual USB port.
- **Xbox mode** for games without PlayStation support: the controller shows up as an Xbox 360 pad, with rumble.
  Per-game profiles can switch the mode automatically when a game starts.
- **Control the PC from the couch.** PS + L2 + R2 turns the controller into a mouse and keyboard
  (sticks, touchpad, ✕ Enter, ○ Esc); the game sees the controller at rest meanwhile.
- **Turn the controller off** by pressing PS three times. Low-battery notifications.
- **Motion for emulators** (optional): a DSU / cemuhook server for Cemu, Dolphin, Azahar and other emulators.
- **A real app.** A calm window that reads like an instrument: the controller as a line drawing with live
  triggers, sticks and touchpad around it, a tray icon, autostart, an installer, and a built-in tester for
  buttons, motion, haptics, triggers, lightbar and speaker.

## A closer look

<table>
  <tr>
    <td width="50%"><img src="docs/images/settings.png" alt="Haptics and audio settings: strength slider, character, latency, controller audio"></td>
    <td width="50%"><img src="docs/images/profiles.png" alt="Game profiles with Elden Ring running in Xbox 360 mode"></td>
  </tr>
  <tr>
    <td align="center"><b>Haptics &amp; audio</b>: strength, <i>Authentic</i> or <i>Smooth</i>, adaptive latency</td>
    <td align="center"><b>Game profiles</b>: Xbox 360 or DualSense per game, switched when it starts</td>
  </tr>
  <tr>
    <td width="50%"><img src="docs/images/motion.png" alt="Live gyroscope and accelerometer readouts"></td>
    <td width="50%"><img src="docs/images/pairing.png" alt="Pairing dialog with a countdown"></td>
  </tr>
  <tr>
    <td align="center"><b>Tester</b>: buttons, sticks, touchpad and motion live, plus haptics and trigger tests</td>
    <td align="center"><b>Pairing</b>: hold Create + PS, up to four controllers</td>
  </tr>
  <tr>
    <td width="50%"><img src="docs/images/pc-control.png" alt="PC control settings with the toggle chord PS + L2 + R2"></td>
    <td width="50%"><img src="docs/images/activity.png" alt="Activity log of the bridge"></td>
  </tr>
  <tr>
    <td align="center"><b>PC control</b>: the controller as mouse and keyboard, on your own button chord</td>
    <td align="center"><b>Activity</b>: what the bridge did, in plain words</td>
  </tr>
</table>

## What you need

- Windows 10 or 11, x64.
- A PS5 controller (DualSense).
- **A dedicated USB Bluetooth dongle** that Unwired can take over. It's tested with the Barrot dongle
  `33FA:0001` (sold as "USB2.0-BT" / "BARROT Bluetooth Adapter"). The dongle is switched to the WinUSB driver,
  so Windows no longer uses it for its own Bluetooth: keep your built-in Bluetooth for headphones and the rest.
- [usbip-win2](https://github.com/vadimgrn/usbip-win2) (`setup.bat` downloads the installer).

## Install

Get one of these from [Releases](https://github.com/cosm1cus/unwired/releases/latest):

- **`unwired-<version>-win-x64-setup.exe`**, the installer. It installs Unwired for your user into
  `%LOCALAPPDATA%\Unwired` (no administrator prompt for the install itself), adds a Start menu shortcut
  and an uninstaller in Settings → Apps.
- `unwired-<version>-win-x64.zip`, the portable build. Unpack it to a folder of your own, for example
  `C:\Unwired` (not inside Program Files: pairing keys, settings and logs are kept next to the exe).

Neither is code-signed yet, so Windows SmartScreen may warn the first time: More info → Run anyway. Then:

1. Run `setup.bat` from the install folder. It checks the dongle and usbip-win2 and downloads the
   installers to `tools\` (Zadig and usbip-win2 from their official GitHub releases).
2. Install usbip-win2 (`tools\USBip-*-x64.exe`).
3. Switch the dongle to WinUSB once: `tools\zadig-*.exe` → Options → List All Devices → pick the dongle
   (`33FA 0001`) → WinUSB → Replace Driver. In other USB ports Unwired switches the driver itself.
   **Don't touch the DualSense in Zadig.**
4. Start Unwired and accept the administrator prompt. It's needed so PC control can click in
   windows that run as administrator. After the first start Unwired runs through a Task Scheduler task
   without a prompt. The task starts a protected copy in `C:\Program Files\Unwired\`, not the exe in your
   folder (any program could replace that one), so after an update the prompt appears once more to
   refresh the copy.
5. Click **Pair a controller** and hold Create + PS on the controller until the light blinks fast.

To update, quit Unwired from its tray icon and run the new installer (or swap in the new exe).
Uninstalling from Settings → Apps also removes the tasks and the protected copy; in the portable build
`autostart_off.bat` does that.

## Measured

Everything below was measured with the tools built into Unwired (`--haptics-ab`, `--triggers`, `--measure`),
which time the controller's own motion sensor against the signal sent to it.

| | Cable | Unwired |
|---|---|---|
| Haptics, signal to felt vibration | ~89 ms | ~91 ms |
| Adaptive trigger effect applied (round trip) | ~29.6 ms | ~31 ms |
| Buttons and sticks, time inside Unwired | — | 0.01–0.2 ms |
| Trigger effects delivered byte for byte | — | 48 / 48 |

Most of the haptics delay is Windows audio itself and is the same on a cable.

## Command line

`unwired.exe --help` lists every option. Useful ones:

| Option | What it does |
|---|---|
| `--console` | text mode with per-second stats (`dev\run_bridge_console.bat`) |
| `--minimized` | start in the tray |
| `--pair` | pair a controller without the window |
| `--gain X` | haptics strength (1.0 = same as a cable) |
| `--no-speaker` | don't send sound to the controller speaker |
| `--trace` | record what a game sends to the controller (`logs\trace\`) |
| `--no-elevate` | don't ask for administrator rights |

`dev\` has the measurement and diagnostics tools: haptics and trigger latency tests, an automatic test
suite, a game trace and USB diagnostics.

## Your data

Unwired doesn't talk to the internet. Its servers listen on `127.0.0.1` only (USB/IP on 3240, the optional
DSU server on 26760). Pairing keys, settings and logs stay in the `data\` and `logs\` folders next to the exe (in the install folder).
Only `setup.bat` goes online, to download Zadig, usbip-win2 and UsbTreeView from their official sites.

## Develop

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

## Layout

| Path | What's there |
|---|---|
| `rust/src/` | The app: Bluetooth stack (`dongle`, `hci`, `host`, `keys`), the controller bridge (`bridge`, `multi`, `ds5`, `opus`), USB/IP server (`usbip`), Xbox mode (`xbox`), DSU (`dsu`), PC control (`pcmode`), measurements (`measure`) |
| `ui/app/` | The window (plain HTML, CSS and JS in Tauri 2); open `index.html` in a browser to see it with demo data (`?page=settings`, `?tab=motion`, `?pair` pick a screen) |
| `scripts/`, `*.bat` | Setup, autostart and diagnostics |
| `rust/tauri.installer.json`, `rust/nsis/` | Installer settings and hooks |
| `dev/` | Measurement and test launchers |

## Support

Unwired is free and stays that way. If it brought your triggers back, you can
[buy me a coffee on Ko-fi](https://ko-fi.com/cosm1cus). Bug reports and ideas in
[issues](https://github.com/cosm1cus/unwired/issues) help just as much.

## Thanks

- [DS5Dongle](https://github.com/awalol/DS5Dongle): the USB descriptors of the virtual wired controller follow it.
- [usbip-win2](https://github.com/vadimgrn/usbip-win2), which makes the virtual USB device possible.
- The Linux `hid-playstation` driver and SDL, for documenting the controller's reports.

## License

[MIT](LICENSE).

Unwired is an independent project, not affiliated with or endorsed by Sony Interactive Entertainment or Microsoft.
PlayStation, PS5 and DualSense are trademarks of Sony Interactive Entertainment Inc.; Xbox is a trademark of Microsoft.
