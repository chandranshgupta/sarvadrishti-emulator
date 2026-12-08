# App launcher and settings (build steps 3 and 4)

Status: **built and tested on a real phone, 2026-12-09.**

## Start it

Double-click `Sarvadrishti.bat` in the project folder. It builds on first use, then opens the Control Center.
The first time, a setup screen asks how much of the PC the phone may use and where its data goes.

## Settings

One file read by both the runtime and the Control Center: `%LOCALAPPDATA%\sarvadrishti\settings.conf`
(`SARVADRISHTI_SETTINGS` overrides it). Command-line flags of `sarvadrishti boot` still win.

| Setting | Default without setup | Notes |
|---|---|---|
| Phone memory / CPUs / graphics | 2 GB, 1, graphics card | Profiles: Low (2 GB, 1), Balanced (3 GB, 2), Max (3 GB, 4) |
| Data folder | `%LOCALAPPDATA%\sarvadrishti` | Setup suggests the emptiest non-Windows drive |
| Run history cap | 2 GB | Oldest finished runs are deleted first |
| Memory strings at shutdown | off | About 450 MB per run when on (`--carve-at-exit`) |
| Phone folder | `<data folder>\disks` | Setup fills in an existing phone if it finds one |

Balanced is recommended on PCs with 12 GB+ RAM and 6+ threads, otherwise Low.

## Commands

| Command | Does |
|---|---|
| `sarvadrishti start` / `stop` / `status` | Phone in the background, using the settings |
| `sarvadrishti apps` | Installed launcher apps as JSON: name, version, icon |
| `sarvadrishti launch <package>` | Starts the phone if needed, opens the app, raises the window |
| `sarvadrishti open <file.apk>` | Starts the phone if needed, installs, opens |
| `sarvadrishti uninstall <package>` | Removes an app |
| `sarvadrishti shortcut <package>` | Desktop shortcut with the app's own name and icon |
| `sarvadrishti associate [--remove]` | `.apk` double-click for the current Windows user |
| `sarvadrishti host-info` | RAM, threads, drives, profiles (used by setup) |

`sarvadrishti-open.exe` is the windowless program behind double-click and shortcuts.

Icons and names come from Android itself: `crates/sarvadrishti-cli/guest/SarvadrishtiApps.java` runs in the phone and
renders each app's icon. Its build output is embedded in `sarvadrishti.exe`
(rebuild with `scripts/build-guest-helper.sh` only if the Java file changes).

## Tested

- Start to booted: 63 s. App list: 20 apps with icons in 4 s.
- Launch, desktop shortcut and APK open (an APK pulled from the phone) worked.
- Control Center: setup, app grid, launch, App Focus on and off.
- Closing the phone window twice exits in 3 s. Before the fix, sarvadrishti froze forever with 2+ CPUs.

## Not done

- `.apk` double-click registration is written but was not run (it changes Windows settings; press the
  button in Settings).
- A brand-new PC gets its components and phone disks from `sarvadrishti setup` (Settings, Components).

## Look

Sarvadrishti design (2026-12-09): navy/blue tokens, Inter and IBM Plex Mono (bundled, licences in
`control-center/ui/fonts/`), wordmark and robot mark from the author's own
project. Phone window: same colours, robot taskbar icon, start-up splash, title `Sarvadrishti — Android`.
Programs are named `sarvadrishti`.

## One window per app

Built and tested 2026-12-09. `sarvadrishti launch <package>` (so every desktop shortcut) opens the app in its
own window when the setting "Open each app in its own window" is on (default) and scrcpy is present.
scrcpy 5.0.1 (Apache-2.0, official release, SHA-256 pinned) lives in `local-assets/scrcpy/`
(git-ignored); install with `scripts/get-scrcpy.sh`. Without it, apps open in the phone window.

- The phone starts without its own window; one phone serves all app windows.
- Title `<App> — Sarvadrishti`, icon = the app's icon; opening it again raises the existing window.
- Measured: first shortcut 49 s (boots the phone), second 5 s; two apps on two displays at once.
- The phone keeps running after the last window closes; stop it from the Control Center.
- The guest encodes each window's video on its CPUs; not measured with games or 3+ windows.
