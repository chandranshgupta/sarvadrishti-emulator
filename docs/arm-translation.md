# Running ARM64 apps in sarvadrishti (user-installed translation package)

Status: **working (2026-12-01).** `--install` ran and `--verify` passed. Shadow Fight 2 v2.45.0
(arm64-v8a only) installed with `primaryCpuAbi=arm64-v8a`, opened and played (user-confirmed).

The Android 13 image has no ARM translator (`ro.product.cpu.abilist = x86_64`). This guide adds
one from [m9rco/Genymotion_ARM_Translation](https://github.com/m9rco/Genymotion_ARM_Translation),
`package/android12-14/system.zip`. You download and install it yourself: the binaries are
third-party prebuilts, not covered by the repo's MIT licence.

## What the package is (inspected 2026-12-01, nothing executed)

- `system.zip` SHA-256 `16beefcc…9670a0`, matching the repo's `SHA256SUMS` and
  `config/libndk-android12-14-arm64.json`. That proves only that the copy is consistent with the
  repo, not who built the binaries.
- Contents: 95 entries. `libndk_translation.so` (Google's ARM translator, originally from ChromeOS,
  per the config's source `zhouziyang/libndk_translation` 12.0.0), 22 proxy libraries, 60 ARM64
  guest libraries under `system/lib64/arm64/`, ARM64 `linker64` and `app_process64`, a binfmt_misc
  runner, `ndk_translation.rc`, linker configs. ARM64 only; no 32-bit ARM.
- The package's own `scripts/native_bridge.py` refuses non-Genymotion devices (it requires
  `ro.genymotion.version`) and would also advertise 32-bit `x86`, which this x86_64-only image
  lacks. So sarvadrishti uses its own installer, `scripts/arm-install.sh`.

## What sarvadrishti provides

- `adb root` (userdebug image) and `adb remount` (overlays on `/system`, `/vendor`, `/product`,
  `/system_ext`), persisted in `target/disks/system.raw`. Google's SDK image is never modified.
- SELinux is permissive on this image; the kernel has `CONFIG_BINFMT_MISC=y`.
- ABI props live in `/system/build.prop`, `/vendor/build.prop` and `/vendor/odm/etc/build.prop`
  (`/odm/etc` is a symlink to it). `ro.dalvik.vm.native.bridge=0` is in `/system/build.prop`.
- The pre-install full disk backup was deleted after the install was confirmed working
  (2026-12-01); `--undo` remains.

## Install (Git Bash, repo folder)

```
scripts/start.sh                       # if the phone is not running
scripts/arm-install.sh --check         # hash + phone check, writes nothing
scripts/arm-install.sh --install       # push files, set props, restart, verify
```

Both take an optional path to the downloaded zip (default
`runtime/downloads/system.zip`; the repository zip also works).

`--install` does this:

1. Checks the payload's pinned SHA-256 and that the phone is rooted Android 13 x86_64 with no
   bridge already set.
2. Backs up the three prop files once, to `target/arm/props-original/`.
3. Runs `adb remount` and pushes `system/` from the zip. It sets the zip's file modes, recreates the
   `libnb.so` symlink and checks the three core binaries against their pinned hashes.
4. Rewrites the ABI lists to `x86_64,arm64-v8a`. Sets `ro.dalvik.vm.native.bridge=libndk_translation.so`,
   `ro.dalvik.vm.isa.arm64=x86_64` and `ro.enable.native.bridge.exec{,64}=1`.
5. Shuts the phone down cleanly, starts it again and runs `--verify`.

`scripts/arm-install.sh --verify` is read-only. It checks the ABI list, the bridge property, the
core hashes and the binfmt_misc registration. Passing means the setup is in place, not that ARM
apps run. The real test is installing and opening an ARM64 APK.

## Undo

`scripts/arm-install.sh --undo` restores the three prop files, deletes the files the install added
(listed in `target/arm/installed-files.txt`) and restarts. Before installing on a new setup,
copy `target/disks/` somewhere safe if you want a full-disk fallback.

## Notes

- Upstream says no runtime verification has been done. Its Android 13/14 payloads are the
  Android 12 build.
- Modded APKs from unknown sources can contain malware. sarvadrishti isolates Android from Windows, but
  do not sign into real accounts inside it.
