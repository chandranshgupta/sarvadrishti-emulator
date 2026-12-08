# sarvadrishti product direction

Status of every item below: **planned, not built**, unless marked otherwise.

## The goal

The main goal is full control of an Android emulator: change anything in it and around it, and use
its full potential. The emulator is the product; the Rust VMM is the means. Rust is a secondary
option and a by-product of that goal, not the goal itself. Every item below serves that goal.

## The product: two separate apps

### 1. Phone app (the sarvadrishti runtime)
- **Double-click any APK** to install and open it in a phone window (Windows file association).
- **Desktop shortcut per Android app.** It launches like a native Windows app with its own icon.
- **Multiple apps open at once**, each in its own window. Several apps can share one VM, or you can
  choose one VM per app for isolation.
- Frameless phone window (built), hover pill toolbar (built, not visually verified).
- Low resource use by default: 1 vCPU, 2 GB RAM (default set). Multi-CPU built: opt-in with
  `--vcpus N` (verified at 2 and 4 vCPUs, 2026-12-01; capped at host threads minus 2).
- Works without the Control Center open.

### 2. Control Center (separate app, Tauri)
- Opens separately, at any time. Neither app needs the other to run.
- Connects to every running sarvadrishti over a local, private channel. It reads, and it changes settings
  only when you choose.
- **Rule: the runtime always records, the Control Center only displays and exports.** Closing the
  Control Center never loses data.

## Control Center features
- **Resources:** profiles Low (default), Balanced, Max, and Auto (sized from your PC's specs):
  vCPUs, RAM (with balloon, so unused RAM goes back to Windows), GPU on/off.
- **Live monitoring:** CPU per vCPU, RAM, disk, network, frame rate, exits.
- **Apps:** installed APKs, with launch, uninstall, clear data, permissions, and create a desktop shortcut.
- **Network:** live connections, DNS log, block or allow per domain, simulate slow or offline networks.
- **Device:** location (GPS), battery, sensors, phone model and profile.
- **Snapshots:** save and restore VM state.
- **ROM store:** choose an Android version.
- **Run history:** every session with its exports, so runs can be compared.

## Data export: each kind of data in the format that fits it

| Data | Format(s) |
|---|---|
| Network traffic | **.pcap** (Wireshark) |
| CPU / RAM / disk / boot-step timelines | **CSV**, **Excel (.xlsx)** |
| Trace / event stream | **JSON Lines** |
| Run summary for AI agents | **Markdown** (directive-style), **XML** |
| Config / device profile | **TOML** or **XML** |
| Human report | **PDF**, **Word (.docx)** |
| Logcat, serial, kernel log | **.txt** |
| Memory dump / strings | **.bin**, plus a strings **.txt** |
| Screen | **MP4** recording, **PNG** screenshots |
| Benchmark results | **CSV**, **Markdown**, **PDF** |

One-click "Export run" writes a folder with all of these and an index file.

## Build order

1. **Engine first:** finish and verify multi-CPU, fix the single-core boot panic, get GPU acceleration
   working on the RTX (the current GPU path crashes).
   Status 2026-12-01: multi-CPU done (`--vcpus`); 1-core panic fixed (10/10 boots); RTX rendering works
   with `--gpu-gl host` (guest renders on the NVIDIA driver, boot 39.8 s vs ~70–75 s on SwiftShader).
   Open: see the phone window on screen with `--gpu-gl host`, then decide whether `host` becomes the
   default with SwiftShader as fallback.
2. **Recording layer in sarvadrishti:** trace IDs through every step (observability-tracing skill), a live data
   channel, and pcap capture in the NAT. All exports depend on this.
   Status 2026-12-02: built and verified on a real boot. Details: `docs/designs/recording.md`.
   Includes the run folder, `events.jsonl`, the AF_UNIX live channel, `sarvadrishti watch`, pcap, serial,
   counters, milestones, and RAM dumps with all strings. App Focus (one app: firewall, per-app
   pcap, CPU/RSS, memory dump) is built too: `docs/designs/app-focus.md`. Open: logcat capture is empty.
3. **App launcher:** APK double-click, desktop shortcuts, several app windows.
   Status 2026-12-09: launch, APK open, shortcuts with app icons and `.apk` association built
   (`docs/designs/launcher.md`). Not built: a separate window per app.
4. **Control Center (Tauri):** live views, resource profiles, exporters for every format above.
   Status 2026-12-02: first version built in `control-center/` (live view, boot, network, serial,
   App Focus controls, files). Details: `docs/designs/control-center.md`. Not built: profiles, exporters.
   Update 2026-12-09: first-run setup with profiles and storage choice, Apps screen, Settings.
5. **Later:** RAM balloon and auto-tuning, snapshots, device profiles, ROM store.
