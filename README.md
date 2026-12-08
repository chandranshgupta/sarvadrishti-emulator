<p align="center"><img src="control-center/ui/brand/logo-color.png" alt="सर्वदृष्टि Sarvadrishti" width="360"></p>

<h3 align="center">An open Android emulator for Windows, written in Rust, that lets you see and change everything.</h3>

<p align="center">Android 13 · x86 <b>and</b> ARM apps · each app in its own window · live traffic, memory and CPU · Apache-2.0</p>

> **Early preview.** It works on real hardware, and this page says exactly what has and has not been
> tested. The program and folder names are still `xavd`.

## Screenshots

| The Control Center: your apps | Live monitoring |
|---|---|
| ![Apps screen with every installed app](docs/screenshots/control-center-apps.png) | ![Live CPU, memory, disk and network graphs](docs/screenshots/control-center-monitor.png) |

| Each app in its own window | | Phone start-up |
|---|---|---|
| <img src="docs/screenshots/app-clock.png" width="240" alt="Clock in its own window"> | <img src="docs/screenshots/app-settings.png" width="240" alt="Settings in its own window"> | <img src="docs/screenshots/phone-splash.png" width="240" alt="Start-up screen"> |

![Component setup: every download with its source, size, licence and test status](docs/screenshots/control-center-components.png)

## Why it is different

Most emulators give you a phone. This one gives you the phone **and everything happening inside it**.

- **Our own virtual machine in Rust**, on Windows' built-in hypervisor (WHPX). The engine uses no
  third-party crates.
- **Both architectures.** x86_64 apps run natively; ARM (`arm64-v8a`) apps run through an optional
  translator.
- **Apps like Windows apps.** Desktop shortcuts with the app's own icon, each app in its own window,
  several at once, one shared phone.
- **App Focus.** Pick one app: everyone else's network is blocked, you get a pcap with only that
  app's traffic, its live CPU and memory, and a dump of just its memory with virtual addresses.
- **Everything is recorded.** Every run has a trace id, timed boot steps, per-second counters, DNS
  lookups, full packet capture, serial log, and on-demand RAM dumps with every string.
- **Yours to change.** `adb root` and a writable `/system` that survives restarts.
- **A Control Center** that sets up the phone for your PC, lists your apps, and shows all of the above
  live.
- **Lean by default.** Nothing large is written to disk unless you ask; you choose the drive.

## Quick start

You need Windows 10 or 11 (64-bit) with virtualization enabled in the BIOS,
[Git](https://git-scm.com), [Rust](https://rustup.rs) with the Visual Studio C++ Build Tools, and
about 30 GB free.

1. Turn on **Windows Hypervisor Platform** (administrator PowerShell, then reboot):

   ```powershell
   dism /online /enable-feature /featurename:HypervisorPlatform /all
   ```

2. Clone it and double-click **`xavd.bat`**. The first build takes a few minutes.

   ```powershell
   git clone https://github.com/chandranshgupta/sarvadrishti-emulator.git
   ```
3. In the Control Center, finish the setup screen, then open **Settings → Components** and press
   Install on each item, top to bottom.
4. Press **Start phone**, or just click an app.

The command line does the same: `xavd setup` lists components, `xavd setup install <id>` installs one.

## Components: where everything comes from

Nothing from third parties is stored in this repository. Setup downloads each item from its official
source onto your PC, **only after you press Install**, and checks it against a pinned checksum.

| Component | Size | Source | Licence | Tested with this project |
|---|---|---|---|---|
| Android 13 image (x86_64, Google APIs, r17) | 1.7 GB | Google | Android SDK Licence | Yes |
| Graphics libraries (Android Emulator) | 457 MB | Google | Android SDK Licence | With 37.1.11; the pinned 37.3.10 download is **not yet tested** |
| adb and disk tools (platform-tools 37.0.3) | 8 MB | Google | Android SDK Licence | Tools yes; this download **not yet tested** |
| Phone disks | made locally | your PC | – | Yes: new phone created and booted |
| scrcpy 5.0.1 (app windows) | 11 MB | [Genymobile/scrcpy](https://github.com/Genymobile/scrcpy) | Apache-2.0 | Yes |
| ARM translator (`libndk_translation`), optional | 9 MB | [m9rco/Genymotion_ARM_Translation](https://github.com/m9rco/Genymotion_ARM_Translation) | **Proprietary third-party binaries, no licence granted** | Yes (Shadow Fight 2 installed and played); one-click install path **not yet tested** |

If you already have Android Studio's SDK, its copies are used and nothing is downloaded again.

**About the ARM translator:** those binaries belong to their owners. This project does not ship them
and grants no rights to them. Installing is your choice and your responsibility. Skip it and x86 apps
still work.

**Tested hardware:** ASUS TUF F15, Intel i5-11400H (6 cores / 12 threads), 16 GB RAM, NVIDIA RTX 3050
Laptop, Windows 10 Pro 22H2. Other hardware is untested: reports are welcome.

## Benchmarks

Measured on the test laptop, December 2026, against Google's emulator (AVD) with the **same image,
the same guest CPUs and the same host cores**. Median of 3 runs.

| Guest CPUs / host cores | Boot: this | Boot: AVD | Open Settings: this | Open Settings: AVD |
|---|---|---|---|---|
| 2 / 2 | 73.8 s | 78.3 s | **1.96 s** | 7.15 s |
| 2 / 4 | 66.0 s | 64.4 s | **1.69 s** | 5.26 s |
| 2 / 6 | **54.7 s** | 79.4 s | **1.59 s** | 5.83 s |
| 4 / 4 | 65.4 s | 65.8 s | **1.21 s** | 3.33 s |
| 4 / 6 | 62.9 s | **46.8 s** | **1.08 s** | 2.48 s |

- **App start (Settings) was 2–4× faster** in every case with a timing.
- **Boot is about equal** to the AVD: faster in some cells, slower in others.
- **Memory is higher:** about 0.3–0.5 GB more host RAM than the AVD.
- These runs used an earlier build with software rendering. With GPU rendering, boot on the same
  laptop took 34–65 s, but that has not been compared with the AVD on equal terms.

Method and raw data: [`docs/benchmark-method.md`](docs/benchmark-method.md),
[`docs/benchmark-report.md`](docs/benchmark-report.md),
[`docs/benchmark-raw-final.csv`](docs/benchmark-raw-final.csv).

## Known limits

- Windows only. Android 13 only.
- ARM support covers 64-bit `arm64-v8a`; 32-bit-only ARM apps do not run.
- No camera, no audio, no Play Store.
- Chrome does not start yet (graphics configuration).
- App windows are video from the phone, encoded on its CPUs; heavy games may be slower there.
- The phone keeps running after the last app window closes; stop it from the Control Center.
- `logcat.txt` in run folders stays empty.

## Safety

This is built for research. Run unknown APKs knowing that the phone has network access through your
PC (use `--net sinkhole` for offline analysis), and never sign in to real accounts inside it. Memory
dumps contain everything the phone held, including anything typed into it.

## How it works

```
crates/
  xavd-hv       Windows Hypervisor Platform binding (loaded at run time)
  xavd-loader   Linux boot protocol, ACPI tables
  xavd-dev      timers, interrupt controllers, Android's goldfish devices
  xavd-virtio   disks, network + NAT, GPU, input, vsock
  xavd-img      Android image parsers
  xavd-trace    run recorder, live channel, settings
  xavd-cli      the `xavd` program: boot, launcher, App Focus, setup
control-center/ the desktop app (Tauri)
```

More detail: [`docs/`](docs/). Tests: `cargo test --workspace`.

## Licence

**Free to use, change and share, including commercially. Please credit the project.**

Our code is licensed under [Apache-2.0](LICENSE). If you redistribute it or build on it, keep the
[`NOTICE`](NOTICE) file and mention: *"Uses Sarvadrishti (xavd) by Chandransh Gupta"*.
Contributions are accepted under the same licence.

Third-party items keep their own licences (table above). Bundled in this repository: Inter and
IBM Plex Mono fonts (SIL OFL 1.1, see `control-center/ui/fonts/`) and Lucide icons (ISC).
The Android robot is reproduced or modified from work created and shared by Google and used according
to terms described in the Creative Commons 3.0 Attribution License. Android is a trademark of Google
LLC. This project is not affiliated with or endorsed by Google, Genymobile or Genymotion.
