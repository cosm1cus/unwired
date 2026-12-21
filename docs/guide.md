<p align="center">
  <img src="images/logo.svg" width="64" alt="Unwired logo">
</p>

<h1 align="center">Unwired guide</h1>

<p align="center">
  Controller shortcuts, PC control, Xbox mode and every page and setting of the app.<br>
  <a href="../README.md">Overview</a> · <b>Guide</b> · <a href="development.md">Development</a>
</p>

---

- [Controller shortcuts](#controller-shortcuts)
- [PC control](#pc-control)
- [Xbox 360 mode](#xbox-360-mode)
- [The window](#the-window)
  - [Controllers](#controllers)
  - [Game profiles](#game-profiles)
  - [Settings](#settings)
  - [Activity](#activity)
- [Tray and autostart](#tray-and-autostart)
- [Several controllers](#several-controllers)
- [Motion for emulators (DSU)](#motion-for-emulators-dsu)
- [Files and logs](#files-and-logs)

## Controller shortcuts

| On the controller | What happens | Change it in |
|---|---|---|
| **Create + PS**, hold until the light blinks fast | Pairs a new controller (while the pairing dialog is open) | Controllers → *Pair a controller* |
| **PS** on a paired controller | Connects it and takes the first free player slot | — |
| **PS + L2 + R2**, held together | Turns [PC control](#pc-control) on or off. The controller taps twice when it turns on, once when it turns off | Settings → PC control → *Toggle with* |
| **PS** three times quickly | Turns the controller off | Settings → System → *Turn off with PS × 3* |

Notes:

- **PS × 3** counts presses shorter than 0.4 s, all three within 1.2 s. PS held together with any other button
  (the PC control chord, for example) doesn't count. The game sees the presses too, so the Steam overlay may flash.
- A short lone **PS** still reaches the game as usual. When the PC control chord includes PS, Unwired holds PS back
  for 0.2 s to see whether the rest of the chord follows, and then passes it on.
- The chord can be any 2 to 4 buttons: press *Change*, hold them on the controller, release. *Default* brings back
  PS + L2 + R2.

## PC control

Use the controller as a mouse and keyboard from the couch. Turn it on in Settings → PC control, then toggle it
with the chord (PS + L2 + R2 by default).

| Controller | Mouse and keyboard |
|---|---|
| Left stick, or one finger on the touchpad | Move the cursor |
| Right stick, or two fingers on the touchpad | Scroll |
| R2, or a touchpad click | Left click |
| L2 | Right click |
| ✕ Cross | Enter |
| ○ Circle | Esc |
| D-pad | Arrow keys |

- While PC control is on, games see an idle controller: sticks centred, nothing pressed. Nothing you do on the
  desktop leaks into the game.
- *Pointer speed* sets how fast the sticks move the cursor.
- To click in windows that run as administrator (Task Manager, installers), Unwired itself needs administrator
  rights. Settings → System → *Administrator rights* shows whether it has them.

## Xbox 360 mode

For games that don't know the DualSense. Windows then sees a wired Xbox 360 controller and the game uses its
built-in XInput support. Rumble works; adaptive triggers, HD haptics, the speaker and the mic don't (XInput has
none of them).

| DualSense | Xbox 360 |
|---|---|
| ✕ ○ □ △ | A B X Y |
| L1 / R1, L2 / R2 | LB / RB, LT / RT |
| L3 / R3 | Left / right stick click |
| Options | Start |
| Create, or a touchpad click | Back |
| PS | Guide |

Switch it per controller on the Controllers page (*Windows sees it as*), or let a [game profile](#game-profiles)
switch it when a game starts. XInput has no motion, so for gyro in this mode turn on the
[DSU server](#motion-for-emulators-dsu) and use an app or emulator that reads it.

## The window

The title bar is the navigation: **Controllers**, **Profiles**, **Settings** and **Activity**. A dot next to
Activity means there are events you haven't seen.

### Controllers

<img src="images/controllers.png" width="760" alt="Controllers page">

On the left are the four player slots, each with the player LED pattern and the battery. *Pair a controller*
opens the pairing dialog.

The selected controller is drawn live: triggers with their travel, both sticks with their position, the touchpad
and every button. Below the drawing:

| Readout | Meaning |
|---|---|
| Battery | Charge, and whether it is charging or full |
| Report rate | Input reports per second from the controller |
| Bridge delay | How long an input report spends inside Unwired, average and worst |
| Windows sees it as | DualSense or Xbox 360 for this controller |

The tabs underneath:

- **Test**: haptics (three taps on the left, on the right, or a 40 Hz to 1 kHz sweep), a chime on the controller
  speaker, adaptive trigger effects (Off, Resistance, Click) and the lightbar colour.
- **Motion**: the gyroscope and accelerometer, live.
- **Link details**: input rate, the delay inside the bridge, the haptics and audio delay, how Windows sees the
  controller, how long it has been connected and how many link hiccups there were.

*Disconnect* drops the link (the controller turns off); press PS to connect it again.

### Game profiles

<img src="images/profiles.png" width="760" alt="Game profiles page">

- **Default mode** is used when no listed game is running. DualSense keeps adaptive triggers, HD haptics,
  speaker and mic; Xbox 360 works in every game through XInput.
- **Add a game**: type its `.exe` name or pick a running app from the list, then choose the mode for it.
- When a listed game starts, every controller switches to its mode (Windows sees the controller re-plugged) and
  a banner shows which game is in charge. When the game closes, the default comes back.

### Settings

<img src="images/settings.png" width="760" alt="Settings page">

**Haptics & audio**

| Setting | What it does |
|---|---|
| Haptics strength | 25 to 200 %. 100 % feels the same as with a USB cable |
| Character | *Authentic*: like a wired DualSense, textures and sharp clicks keep their grit. *Smooth*: filtered above ~1.3 kHz, softer, but rough textures feel about 6 dB weaker |
| Latency | *Auto*: as fast as a cable while only haptics use the radio, and the safe setting while the speaker or mic is in use. *Reliable*: always the safe setting, about 25 ms slower, but nothing drops far from the dongle or with lots of Wi-Fi around |
| Quiet haptics | Very faint effects that Bluetooth would round to silence are sent at the weakest strength instead |
| Controller audio | *Auto*: speaker audio is sent only while there is some (less radio traffic, faster buttons, no mic dropouts). *Always on*: sent even when silent. *Off*: haptics only, the speaker and headset jack stay silent |

**PC control**: on or off, the *Toggle with* chord and *Pointer speed*. See [PC control](#pc-control).

**Emulators**: the *Motion server (DSU)*. See [Motion for emulators](#motion-for-emulators-dsu).

**Notifications**

| Setting | What it does |
|---|---|
| Low battery warning | At 20 % and 10 %: a Windows notification and short clicks in the controller. Windows hides notifications during full-screen games |

**System**

| Setting | What it does |
|---|---|
| Turn off with PS × 3 | See [shortcuts](#controller-shortcuts) |
| Start with Windows | Starts minimized to the tray when you sign in |
| Minimize to tray | The minimize button hides the window to the notification area. Closing the window quits |
| Administrator rights | Whether Unwired runs with them (needed for PC control in admin windows) |
| Logs and data | Opens the `logs\` and `data\` folders |

**Paired controllers**: every paired controller with its player slot. *Forget* removes its pairing keys; pair it
again with Create + PS.

### Activity

<img src="images/activity.png" width="760" alt="Activity page">

What the bridge did, in plain words: controllers connecting and leaving, the dongle, mode switches, battery
warnings. *Open log* opens the detailed technical log.

## Tray and autostart

- Left click on the tray icon opens the window. Right click: *Open Unwired* and *Quit*.
- **Quit from the tray** before you update or unplug things: quitting detaches the virtual USB controller
  cleanly.
- *Start with Windows* runs Unwired at sign-in, minimized, through a Task Scheduler task, so there's no
  administrator prompt each time.

## Several controllers

Up to four controllers, each on its own virtual USB port, so games see four wired DualSenses. Players are
numbered in the order the controllers connect, and the player LEDs under the touchpad show the number, as on a
console. The dongle can call only one lost controller at a time, so after an interruption they come back one by
one.

## Motion for emulators (DSU)

Settings → Emulators → *Motion server (DSU)* starts a cemuhook-compatible server on `127.0.0.1:26760`. Point Cemu,
Dolphin, Azahar or another emulator with DSU support at it for gyro and accelerometer data. It's only needed when
an emulator is set to DSU, or for gyro in Xbox 360 mode. Leave it off otherwise: then it does no work at all.

## Files and logs

Everything lives in the install folder (`%LOCALAPPDATA%\Unwired` for the installer, or the folder of the
portable build).

| Path | What's there |
|---|---|
| `data\` | Pairing keys, settings, the dongle state, live stats |
| `logs\bridge_log.txt` | The detailed log of this run, with a time on every line (`bridge_log_prev.txt` is the run before) |
| `logs\dongle_drops.txt` | One line per time the dongle stopped answering, never rotated |
| `logs\dongle_drop_<time>.txt` | The dongle traffic from the last seconds before that drop |
| `logs\trace\` | Game traces from `--trace` |

When something goes wrong, the log and the latest `dongle_drop_*.txt` are the most useful things to attach to an
[issue](https://github.com/cosm1cus/unwired/issues).
