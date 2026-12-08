# Control Center (build step 4, first version)

Status: **first version built and checked against real phones, 2026-12-02.** Rule from the
product plan: the runtime always records; the Control Center only displays, and sends a command
only when the user clicks.

## What it is

A separate Tauri v2 desktop app in `control-center/` with its own Cargo workspace, so the
zero-dependency runtime workspace is untouched. The page is plain HTML, CSS and JavaScript with no
build step. Run it with `cargo run` in that folder (debug build checked; release not built yet).

It needs no running phone: saved runs open from their `events.jsonl`.

## How it talks to the runtime

- **Runs list:** reads `%LOCALAPPDATA%\sarvadrishti\runs` (override with `SARVADRISHTI_RUNS_DIR`) and each run's
  `run.json`. A run is live when `live.sock` exists (checked with `symlink_metadata`, since Windows
  stores an AF_UNIX socket as a reparse point that `exists()` reports as missing).
- **Live view:** connects to `<run>/live.sock` with the `sarvadrishti-trace` client, receives the replay,
  then live events, in batches every 150 ms. Every selection opens a fresh stream (full history)
  and closes the old one; each stream has a token so stale batches are ignored.
- **Commands:** `ping`, `dump`, `focus <pkg>`, `focus-apk <path>`, `unfocus`, `focus-dump`. The
  runtime validates them again; the page and backend only send what the buttons offer.
- **Files:** a text preview of `.txt`, `.json` and `.jsonl` files in a run folder. Names are limited
  to `[A-Za-z0-9._-]`, no hidden files, no path separators, run ids are validated the same way.

## Sections (2026-12-09)

- **Setup** (first run): profile with a recommendation for this PC, memory, CPUs, graphics, data
  folder and drive, history cap, phone folder, `.apk` association.
- **Apps:** icons and names from the phone; open, Focus, desktop shortcut, remove; drop an APK to
  install it. **Monitor:** the run views below. **Settings:** the setup form again.
- Phone start/stop and state sit in the left bar. See `launcher.md`.

## Monitor tabs

| Tab | Shows |
|---|---|
| Live | host CPU and memory of sarvadrishti, VM exits per second, disk and network rates, GPU submits and errors, per-vCPU runs, exit kinds, per-disk totals |
| Boot | milestones with times, every recorded step with duration and status |
| Network | DNS lookups (count, first seen), connections attributed to the focused app, totals |
| Serial | the kernel console |
| App Focus | focus an app or APK, turn it off, dump its memory, live process/RSS/CPU/sockets, step history; whole-phone RAM dump |
| Files | run folder files with sizes and previews |
| Events | the raw event stream |

## Checked

- Backend unit tests: path validation, `run.json` parsing (2 pass).
- Opened real runs: a finished run (4,181 events) and two live runs; counters, graphs, runs list.
- Re-selecting a live run brings back the full history (this was a bug, fixed with stream tokens).
- App Focus from the UI on an isolated test phone (own adb port, copy-on-write disks): command
  reached the runtime, focus started, firewall step ran, stats streamed, turn-off wrote the pcap.

## Known limits

- **Focus needs root on the phone.** `scripts/start.sh` enables it; a phone booted by hand has to
  run `adb root` first (reported to the runtime side; the focus worker should do this itself).
- When several phones are live, `sarvadrishti watch` and `sarvadrishti focus` pick the newest; the Control Center
  always uses the run you selected.
- Not built yet: profiles (Low/Balanced/Max/Auto), exporters (CSV, Excel, PDF, Word, MP4), network
  block/allow per domain, device settings, snapshots, a release build and installer.
- The page is checked through WebView2's debugging port and screenshots; it has no automated UI tests.
