# Roadmap

Plans, not promises. Nothing here is started unless it says so.
Last updated: 2026-12-22.

## Next: regular Bluetooth, without the dedicated dongle

Use the PC's own Bluetooth through Windows. The dedicated dongle stays as the lowest-latency option.

**Constraint: no HidHide**, neither required nor bundled. A game must still not see two controllers (the real one
and the virtual one), so the real one has to be hidden some other way. In this order:

1. **Windows' own device permissions.** Set a security descriptor on the real controller's HID device
   (`DEVPKEY_Device_SecuritySDS`) so that only Unwired can open it. No extra driver.
2. **Our own Bluetooth stack on other USB adapters**, if the first way fails. Windows never sees the controller, so
   there is nothing to hide. The adapter then belongs to Unwired alone, and Realtek and Intel adapters need their
   firmware loaded by us.
3. **Our own filter driver in Rust**, only as a last resort. It needs Microsoft's signature (a paid EV certificate
   and registration in the hardware program), and a bug in it is a blue screen.

### First step: a small test, separate from the app

Setup: give the dongle back to Windows, pair the controller with Windows, and put everything back afterwards.

- [ ] Does the permission apply to a Bluetooth DualSense, and does it survive a reconnect and a restart?
- [ ] Can games and Steam still open the controller? Check programs running as administrator too.
- [ ] Does the controller still show up in game lists, and does that cause trouble?
- [ ] Can Unwired itself still open it?
- [ ] Is access always restored after exit, after a crash and after uninstalling?
- [ ] Haptics and trigger latency through Windows' Bluetooth, measured the same way as for the dongle and the cable.

**Go on if** the controller is reliably hidden, access always comes back and latency is close to the dongle's.
Otherwise move to the second way.

## Ideas after that

- **Haptics calibration.** The controller vibrates, its accelerometer measures the response, and Unwired adjusts the
  strength to that particular controller.
- **Couch scene.** Turning the controller on moves picture and sound to the TV and opens Steam Big Picture; turning it
  off puts everything back.
- **Trigger library.** Record a trigger effect in a game that has it and use it in a game that doesn't.
- **Radio channel control.** Keep the dongle off busy frequencies and explain dropouts. First check that the Barrot
  dongle supports it.
- **Battery time left** instead of a percentage alone.
- **Haptics from game sound** for games without DualSense support.
- **DSX mods**: accept trigger and lightbar effects from game mods made for DSX.
- **Update check** inside the app. Unwired doesn't go online today, so it should be the user's choice.
- **Faster recovery after a dongle drop**: load its firmware ourselves, about 2 s (estimate) instead of 15–20 s.

## Not planned

- Advanced button remapping and gyro aiming: Steam Input already does this for free.
