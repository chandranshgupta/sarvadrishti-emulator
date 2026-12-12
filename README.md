<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="control-center/ui/brand/logo-dark.png">
    <img src="control-center/ui/brand/logo-color.png" alt="सर्वदृष्टि Sarvadrishti" width="360">
  </picture>
</p>

<h3 align="center">An open Android emulator for Windows, written in Rust, that lets you see and change everything.</h3>

<p align="center">
  <b>Runs from 1 CPU and 2 GB</b> · <b>x86 and ARM apps</b> · <b>swappable ROMs (in development)</b> · <b>each app in its own window</b> · <b>live traffic and memory inspection</b>
</p>

| Highlight | What you get |
|---|---|
| <img src="docs/icons/layers.svg" width="18" height="18" alt=""> **Its own engine, in Rust** | A virtual machine on Windows' built-in hypervisor, with no third-party crates in the engine |
| <img src="docs/icons/memory-stick.svg" width="18" height="18" alt=""> **Light** | Starts with 1 CPU and 2 GB of phone memory; booted 10 of 10 times on a single core |
| <img src="docs/icons/gauge.svg" width="18" height="18" alt=""> **Quick apps** | Opened Settings 2–4× faster than Google's emulator [in our benchmarks](#benchmarks) |
| <img src="docs/icons/arrow-down-up.svg" width="18" height="18" alt=""> **x86 and ARM** | x86_64 apps natively; 64-bit ARM apps through an optional translator |
| <img src="docs/icons/refresh-cw.svg" width="18" height="18" alt=""> **Swappable Android ROMs** | **In development:** choose the Android version or ROM the phone runs. Today it runs Android 13 |
| <img src="docs/icons/layout-grid.svg" width="18" height="18" alt=""> **Apps like Windows apps** | One window per app, desktop shortcuts with the app's own icon, drag in an APK |
| <img src="docs/icons/search.svg" width="18" height="18" alt=""> **See everything** | Full packet capture, DNS, RAM dumps with every string, CPU and disk graphs, all live |
| <img src="docs/icons/scan-line.svg" width="18" height="18" alt=""> **App Focus** | One app only: block everyone else, get its pcap, its memory and its stats |
| <img src="docs/icons/wrench.svg" width="18" height="18" alt=""> **Change everything** | `adb root`, writable `/system`, editable build properties, all source open |
| <img src="docs/icons/download.svg" width="18" height="18" alt=""> **One-click setup** | `Sarvadrishti.bat` checks, repairs and installs; every download is pinned and checksummed |
| <img src="docs/icons/activity.svg" width="18" height="18" alt=""> **Your graphics card** | The phone's screen is drawn on your GPU |
| <img src="docs/icons/lock.svg" width="18" height="18" alt=""> **Private** | No account; the emulator itself sends no telemetry; offline mode for unknown apps; your data stays on the drive you pick |
| <img src="docs/icons/badge-check.svg" width="18" height="18" alt=""> **Free** | Apache-2.0, commercial use allowed, [just give credit](#licence) |

> **Early preview.** It works on real hardware, and this page says exactly what has and has not been
> tested. **Android 13 today**; swappable Android versions and ROMs are in development.

## Screenshots

| The Control Center: your apps | Live monitoring |
|---|---|
| ![Apps screen with every installed app](docs/screenshots/control-center-apps.png) | ![Live CPU, memory, disk and network graphs](docs/screenshots/control-center-monitor.png) |

| Each app in its own window | | Phone start-up |
|---|---|---|
| <img src="docs/screenshots/app-clock.png" width="240" alt="Clock in its own window"> | <img src="docs/screenshots/app-settings.png" width="240" alt="Settings in its own window"> | <img src="docs/screenshots/phone-splash.png" width="240" alt="Start-up screen"> |

![Component setup: every download with its source, size, licence and test status](docs/screenshots/control-center-components.png)

## The story behind it

[Why I picked this problem](#why-i-picked-this-problem) ·
[What the work needed](#what-the-work-needed) ·
[Approach and trade-offs](#approach-and-trade-offs) ·
[Decisions I made](#decisions-i-made) ·
[What changed after testing](#what-changed-after-testing)

### Why I picked this problem

I was doing Android dynamic analysis. Some malware checks whether it is running in an emulator by
reading `build.prop`, and behaves differently when it finds one. I wanted to change those values and
could not get it working. The Play Store images I was using are production builds, and
[Google's documentation](https://developer.android.com/studio/run/managing-avds) says you cannot get root
on them. I tried a Magisk module and it did not work. In the free version of Genymotion the root
toggle was there but greyed out, so I could not turn it on.

This describes what I ran into, not what is impossible. Google's emulator can make the system writable on
other image types (`-writable-system`, then `adb remount`, see
[the emulator command-line docs](https://developer.android.com/studio/run/emulator-commandline)).

Once my automated dynamic analysis was finished, I turned to this problem: build a free, public
emulator that allows it, with all the features in one place.

### What the work needed

- **Root and a writable system**, so `build.prop` can be edited by hand.
- **Seeing everything from outside the phone**: network traffic, DNS lookups and memory, in a place
  the app cannot reach.
- **x86 and ARM apps**, because samples come as both.
- **One app at a time**, so its traffic and memory are not mixed with the rest.
- **Safe to run hostile apps**: offline by default, a throwaway disk, and no way to the home network.
- **Free, and easy for other people to set up**, not just on my machine.

### Approach and trade-offs

I wrote the virtual machine myself, in Rust, on the Windows Hypervisor Platform, instead of patching an
existing emulator. That way the device, its properties and what leaves it are all ours to change.

The costs, plainly:

- **Windows only.** Android 13 only for now; swappable versions are in development.
- **It reuses Google's graphics libraries**, which are downloaded and checked, not bundled.
- **A 2 GB phone is the smallest that works.** I tested 1 GB, 768 MB and 512 MB; none were usable.
- **ARM apps need a third-party translator** that is optional and never bundled.
- **No independent security audit yet.**

### Decisions I made

- **Open source, Apache-2.0, with credit.** Use it freely, just say where it came from.
- **Nothing proprietary ships in the repository.** Every download is asked about first and checked
  against a pinned checksum.
- **Analysis mode is offline by default**, with a decoy phone of made-up contacts and bait files, and a
  detector that shows which bait left the phone.
- **Only measured numbers.** The benchmarks include the runs where Google's emulator was faster.

### What changed after testing

- **Memory figures were wrong and are corrected.** The "4.5 GB" number came from a 3 GB phone. A 2 GB
  phone holds about 2.7 GB after boot; the memory diet brings the idle figure down to roughly
  0.2 to 0.6 GB.
- **"System UI isn't responding" was tracked down.** Software graphics on 1 CPU and 2 GB caused it, so
  Analysis mode now uses at least 2 CPUs and 3 GB. A launcher check that made System UI freeze was
  replaced with a lighter one.
- **The guest could reach the home network.** Private address ranges are now blocked in every mode.
- **Chrome now runs.** It failed during graphics start-up until the Android version was passed to the
  graphics library.
- **Android's own start-up screens no longer show.** "Pixel is starting" and the Google logo used to
  appear between the boot animation and the home screen. Android reports boot done up to 16 s before
  the home screen is really up, so a branded animated screen now stays until the launcher is on screen
  (measured: boot done at 47.9 s, launcher at 53.7 s, screen handed over at 54.3 s).
- **The project was renamed** from xavd to Sarvadrishti, so the name says what it does.

## For everyday users and for analysts

**Just want to use Android apps on your PC?** Double-click `Sarvadrishti.bat`, press Install once, then
click an app. Apps open like Windows programs, each in its own window, with desktop shortcuts. Drop an
APK on the window to install it.

**Analysing Android malware?** This is what the project was built for: see below.

**Light by default.** The phone starts with 1 CPU and 2 GB of memory, and you give it more only if you
want. **It runs on a single CPU core:** in testing it booted 10 out of 10 times limited to one core
(about 74 s), and in a one-core comparison run Settings opened in about 1.0 s against 4.6 s on
Google's emulator (which booted faster there, 63 s). The
phone holds about its own size plus 0.5 GB of your PC's memory while it starts and settles, and
the memory diet gives most of that back when idle (measured below), so 8 GB of RAM or more is recommended. It has
**not yet been tested on low-end hardware**; reports are welcome.

## Built for Android malware analysis

- **Observe from outside.** Packet capture, DNS lookups, serial log and RAM dumps are taken by the
  emulator itself, so the sample cannot switch them off from inside Android.
- **Isolate one sample.** App Focus blocks every other app's network and gives you a pcap and memory
  strings for just that app. `--net sinkhole` runs fully offline.
- **Change anything, for anti-evasion work.** Malware often looks for signs of an emulator. Here you can
  change those signs, because the system is writable and the whole emulator is open source.

### Changing build properties by hand

With the phone running:

```powershell
adb -s 127.0.0.1:5556 root
adb -s 127.0.0.1:5556 remount
adb -s 127.0.0.1:5556 pull /system/build.prop
```

Edit the file (for example `ro.product.model`, `ro.product.manufacturer`, `ro.build.fingerprint`;
`/vendor/build.prop` has its own copies), keep a backup of the original, then:

```powershell
adb -s 127.0.0.1:5556 push build.prop /system/build.prop
adb -s 127.0.0.1:5556 shell chmod 600 /system/build.prop
```

Stop and start the phone to apply it. The change stays across restarts.

**Deeper changes are in the source:** the network card's MAC address and the kernel boot settings are
set in `crates/sarvadrishti-cli/src/main.rs` and `launcher.rs`. Some of them (such as
`androidboot.hardware=ranchu`) are needed for Android to boot.

**Be realistic:** there is no ready-made "stealth" profile yet, and editing properties does not hide
virtual hardware or timing. A determined sample can still detect an emulator.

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

## What it uses: measured results

All numbers are from one laptop (ASUS TUF F15, i5-11400H, 12 threads, 16 GB, Windows 10) and were
measured with Windows' own counters on the emulator process. Nothing here is estimated.

**While it runs** (Auto picked a 2 GB phone, 2 CPUs and the host graphics card):

| Phone state | Host CPU | GPU | Memory held in RAM |
|---|---|---|---|
| Idle at the home screen | 0.22 cores (1.8% of 12 threads) | 0% busy, 156 MB graphics memory | 130 MB |
| Scrolling and opening apps | 1.04 cores (8.6%) | 12% busy on average, 23% at peak | 214 MB |
| Starting up (the memory diet waits until Android is ready) | not measured | not measured | up to about 2.7 GB |

**Memory, with and without the memory diet** (idle, after boot):

| Phone | Without diet | With diet | Reserved by Windows |
|---|---|---|---|
| 2 GB | 2.7 GB | 0.2 to 0.6 GB | about 3.2 GB |
| 3 GB | 3.6 GB | not measured | about 4.1 GB |

The diet hands the emulator's unused pages back to Windows. It does not shrink what Windows reserves
for the phone, and it can write to the Windows page file.

**What Auto picked on this laptop at different moments** (it reads free memory each time the phone starts):

| Free memory at start | CPUs | Memory | Graphics |
|---|---|---|---|
| 6.3 GB | 4 | 3 GB | your graphics card |
| 5.2 GB | 2 | 2.5 GB | your graphics card |
| 4.6 GB | 2 | 2 GB | your graphics card |
| 2.3 GB | 1 | 2 GB | your graphics card |

**How small can the phone be?** Smaller than 2 GB failed on this Android image:

| Phone memory | Result |
|---|---|
| 2 GB | boots, no "not responding" errors |
| 1 GB | boots, 6 errors and 5 apps killed |
| 768 MB | boots, 15 errors, unusable |
| 512 MB | did not finish booting in 5 minutes |

## How it compares

Measured on the same laptop for Google's emulator, and published by each vendor for the rest, with a source on every figure. "Not found" means I looked and could not find an official page.

### Measured here: Sarvadrishti against Google's Android Emulator

Same laptop (i5-11400H, 12 threads, 16 GB), same Android 13 Google APIs x86_64 image, 2 GB, 2 CPUs, host graphics card, a window, cold boot. Google's emulator 37.1.11. One run each, measured with Windows' own counters; Sarvadrishti was measured with its memory diet on. **Google's emulator boots faster and used less GPU here.**

| Measure | Sarvadrishti | Google Android Emulator |
|---|---|---|
| Boot to home screen | 47.9 s to boot done, launcher up at 53.7 s | 40 s (its own log: 42.7 s) |
| CPU, idle at home screen | 0.22 cores (1.8% of 12 threads) | 2.04 cores (17.0%) |
| CPU, scrolling and opening apps | 1.04 cores (8.6%) | 2.00 cores (16.6%) |
| GPU busy, idle | 0% | 5.8% average |
| GPU busy, scrolling | 12.4% average, 23.2% peak | 5.3% average, 8.7% peak |
| GPU memory, idle | 156 MB dedicated + 121 MB shared | 479 MB dedicated + 142 MB shared |
| Memory held in RAM, idle | 130 MB with the memory diet (about 2.7 GB without it) | 2,886 MB |
| Memory held in RAM, scrolling | 214 MB with the diet | 2,942 MB |
| Memory reserved by Windows | about 3.2 GB | 4.2 GB idle, 4.4 GB scrolling |

### Published figures for each emulator

| Emulator | Minimum RAM | Recommended | Root | ARM apps on Windows | Price |
|---|---|---|---|---|---|
| Sarvadrishti | Phone: 2 GB (tested). PC minimum: untested | Auto picks 2 to 3 GB; ideal 4 CPUs, 3 GB | <code>adb root</code> and writable <code>/system</code> (tested) | Optional third-party translator (tested with one game) | Free, Apache-2.0 |
| Google Android Emulator | 16 GB for Android Studio and the emulator [[G1]](https://developer.android.com/studio/install); Android 17 (API 37) devices need 4 GB each [[G2]](https://developer.android.com/studio/releases/emulator) | 32 GB [[G1]](https://developer.android.com/studio/install) | Not on Play Store images, they are signed with a release key [[G3]](https://developer.android.com/studio/run/managing-avds). Other images: <code>-writable-system</code> then <code>adb remount</code> [[G4]](https://developer.android.com/studio/run/emulator-commandline) | Yes, translation on Android 11+ Google APIs and Play images, for development and debug use only [[G5]](https://android-developers.googleblog.com/2020/03/run-arm-apps-on-android-emulator.html) | Free download [[G6]](https://developer.android.com/studio) |
| BlueStacks 5 | 4 GB [[B1]](https://support.bluestacks.com/hc/en-us/articles/360056129211-System-requirements-for-BlueStacks-5) | 8 GB or more and an SSD [[B1]](https://support.bluestacks.com/hc/en-us/articles/360056129211-System-requirements-for-BlueStacks-5) | No official page found | No official page found | Free to download, a paid version exists [[B3]](https://www.bluestacks.com/download.html) |
| Genymotion Desktop | 16 GB or more [[M1]](https://docs.genymotion.com/desktop/Get_started/Requirements/) | Per device: 4 GB (Android 10 to 13), 4 to 8 GB (Android 14+) [[M5]](https://support.genymotion.com/hc/en-us/articles/360003064937-Genymotion-Desktop-is-very-slow-and-unstable) | Toggle documented for Android 10+ images [[M2]](https://docs.genymotion.com/features/root/); greyed out in the free edition for the author of this project | Not on Windows desktop, x86_64 only (Genymotion Q&A) [[M4]](https://rozz.genymotion.com/qna/does-genymotion-desktop-still-support-arm-translation-or-onl.html) | Free personal-use edition; paid individual plan $239.99 a year per computer [[M3]](https://www.genymotion.com/pricing/) |
| LDPlayer 9 | 2 GB [[L1]](https://www.ldplayer.net/support/pc-system-requirements-for-android-emulator.html) | 16 GB, Core i5-10500, GTX 1660 Ti [[L2]](https://www.ldplayer.net/support/ldplayer9-faster-higher-smother-android-emulator.html) | Settings, Other, Enable ROOT permission [[L3]](https://www.ldplayer.net/support/ldplayer-adb-command-usage-guide.html) | No official page found | Not checked |
| NoxPlayer | 4 GB [[N1]](https://support.bignox.com/ja/tutorial/spec) | 8 GB [[N1]](https://support.bignox.com/ja/tutorial/spec) | Root switch in System Settings (2015 to 2016 docs) [[N2]](https://www.bignox.com/blog/how-to-root-nox-app-player/) | Not checked | Called free on its blog, not verified [[N2]](https://www.bignox.com/blog/how-to-root-nox-app-player/) |
| MEmu Play | 2 GB, 4 GB on 64-bit [[U1]](https://www.memuplay.com/blog/system-requirements.html); newer help articles say 4 GB | 8 GB [[U1]](https://www.memuplay.com/blog/system-requirements.html) | Root mode in Advanced settings (2016 manual) [[U2]](https://www.memuplay.com/blog/wp-content/uploads/2016/02/MEmu_Manual_January_2016.pdf) | Not checked | Not checked |

### What the vendors claim about their own speed

| Vendor | Claim (vendor-run, not independent) |
|---|---|
| BlueStacks | Its own test: lowest RAM; LDPlayer 26% higher, Nox 53% higher, MEmu 31% higher (single instance) [[B2]](https://www.bluestacks.com/bluestacks-vs-ldplayer-vs-memu-vs-nox.html) |
| LDPlayer | Its own test, LDPlayer 14 against BlueStacks 5 (Android 13), 10 Clash of Clans instances: CPU 42.39% against 61.08%, 13% less committed memory [[L4]](https://www.ldplayer.net/blog/ldplayer-vs-bluestacks.html) |

Each vendor's own test says it wins, so these cannot all be right; no independent test with stated hardware was found. Whether each emulator's source code is published was not checked. Everything above was checked on 2026-12-13.

## What PC do you need?

| | Phone | Your PC |
|---|---|---|
| **Minimum** (what we tested) | 1 CPU, 2 GB. Smaller phones failed: 1 GB gave repeated "not responding" errors, 768 MB was unusable, 512 MB did not boot | Windows 10 or 11, 64-bit, with Windows Hypervisor Platform on; about 2.7 GB held right after boot, then roughly 0.3 to 0.6 GB when idle with the memory diet |
| **Ideal** (the most Auto will use) | 4 CPUs, 3 GB | 8+ threads and 6 GB+ free memory, plus a graphics card |

- **Auto** (the default) picks CPUs, memory and graphics from your PC each time the phone starts,
  and keeps some for Windows. You can set "use at most" limits, or switch to **Manual** and choose
  exact numbers. The Control Center shows how your PC compares to the minimum and ideal.
- **Memory diet** (on by default when your PC is short of memory): the emulator hands its unused pages back to Windows. A 2 GB phone held 2.7 GB without it and 0.3 to 0.6 GB idle with it. Windows still reserves the phone's full size (about 3.2 GB for a 2 GB phone), and the diet can write to the Windows page file.
- Auto decides **once, at start**. It does not resize a running phone.
- 3 GB is the current ceiling for phone memory, however much RAM your PC has.
- **Analysis mode** always uses at least 2 CPUs and 3 GB, because it ran badly below that.
- All numbers come from one laptop (12 threads, 16 GB). PCs below the minimum are untested.

## Quick start

You need Windows 10 or 11 (64-bit) with virtualization enabled in the BIOS,
[Git](https://git-scm.com), [Rust](https://rustup.rs) with the Visual Studio C++ Build Tools, and
about 30 GB free.

1. Turn on **Windows Hypervisor Platform** (administrator PowerShell, then reboot):

   ```powershell
   dism /online /enable-feature /featurename:HypervisorPlatform /all
   ```

2. Clone it and double-click **`Sarvadrishti.bat`**. It checks your PC, installs or builds what is
   missing (asking first), and opens the Control Center. The first build takes a few minutes.

   ```powershell
   git clone https://github.com/chandranshgupta/sarvadrishti-emulator.git
   ```
3. Press **Start phone**, or just click an app.

| Command | Does |
|---|---|
| `Sarvadrishti.bat` | check, repair, set up and open the Control Center |
| `Sarvadrishti.bat setup` | install or repair components, including optional ARM support |
| `Sarvadrishti.bat doctor` | check everything and change nothing |
| `Sarvadrishti.bat phone` / `stop` | start or stop the phone |
| `Sarvadrishti.bat logs` / `test` | live events from a running phone / run the tests |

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

- Windows only. Android 13 only for now; swappable ROMs are in development.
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
  sarvadrishti-hv       Windows Hypervisor Platform binding (loaded at run time)
  sarvadrishti-loader   Linux boot protocol, ACPI tables
  sarvadrishti-dev      timers, interrupt controllers, Android's goldfish devices
  sarvadrishti-virtio   disks, network + NAT, GPU, input, vsock
  sarvadrishti-img      Android image parsers
  sarvadrishti-trace    run recorder, live channel, settings
  sarvadrishti-cli      the `sarvadrishti` program: boot, launcher, App Focus, setup
control-center/ the desktop app (Tauri)
```

More detail: [`docs/`](docs/). Tests: `cargo test --workspace`.

## Licence

**Free to use, change and share, including commercially. Please credit the project.**

Our code is licensed under [Apache-2.0](LICENSE). If you redistribute it or build on it, keep the
[`NOTICE`](NOTICE) file and mention: *"Uses Sarvadrishti by Chandransh Gupta"*.
Contributions are accepted under the same licence.

Third-party items keep their own licences (table above). Bundled in this repository: Inter and
IBM Plex Mono fonts (SIL OFL 1.1, see `control-center/ui/fonts/`) and Lucide icons (ISC).
The Android robot is reproduced or modified from work created and shared by Google and used according
to terms described in the Creative Commons 3.0 Attribution License. Android is a trademark of Google
LLC. This project is not affiliated with or endorsed by Google, Genymobile or Genymotion.
