#!/usr/bin/env bash
# ARM64 app support for sarvadrishti's Android 13 image, using the libndk_translation payload from
# m9rco/Genymotion_ARM_Translation (package/android12-14/system.zip) that YOU downloaded.
# Hinglish: package ka apna installer sirf Genymotion pe chalta hai (ro.genymotion.version maangta
# hai) aur 32-bit x86 bhi advertise karta hai jo hamari x86_64-only image me nahi hai — isliye
# yeh sarvadrishti-specific installer: wahi pinned files, sirf arm64-v8a ABI, aur sahi prop files.
#
# Usage (Git Bash, repo folder, phone already running via scripts/start.sh):
#   scripts/arm-install.sh --check   [ZIP]   # sirf hash + phone readiness, kuch nahi likhta
#   scripts/arm-install.sh --install [ZIP]   # files + props likho, phir phone restart karo
#   scripts/arm-install.sh --verify          # read-only: ABI list, core hashes, binfmt
#   scripts/arm-install.sh --undo            # props wapas + translator files hatao, restart
# ZIP = repo download (Genymotion_ARM_Translation-master.zip) ya seedha system.zip.
# Default: runtime/downloads/system.zip (`sarvadrishti setup install arm` yahan laata hai).
set -euo pipefail
. "$(dirname "$0")/lib.sh"

# Bina argument (jaise Explorer se double-click) chupchaap --check na chale: usage dikhao aur ruko.
if [ $# -eq 0 ]; then
  echo "usage: scripts/arm-install.sh --check | --install | --verify | --undo [ZIP]"
  echo "Nothing was done. Run it from Git Bash with --install to install."
  read -rp "Press Enter to close" _ || true
  exit 2
fi
MODE="$1"
ZIP="${2:-$ROOT/runtime/downloads/system.zip}"
# Pinned hashes — repo ke config/libndk-android12-14-arm64.json se (2026-12-01 ko inspect kiya).
PAYLOAD_SHA=16beefcc4f1315fd4b4c7b7fcd5dd0df88ad6f2c0f0e141fc8aea94f3f9670a0
declare -A CORE=(
  [/system/lib64/libndk_translation.so]=c05f2b7ef51d3c855576ae53c25f7511d0490695ca1bf6b16269627be6dbdb51
  [/system/bin/arm64/linker64]=aceb204d6454f764bb134aba33dc13e3145e6b0f78545d207edd1efe1048f42a
  [/system/bin/ndk_translation_program_runner_binfmt_misc_arm64]=4413d1c1163179aa033d7e981e026e0142704f18f4c2d3612713fe022f824bc6
)
# Prop files jo Android 13 image sach me padhti hai (/odm/etc -> /vendor/odm/etc, vendor overlay).
PROPS=(/system/build.prop /vendor/build.prop /vendor/odm/etc/build.prop)
WORK="$ROOT/target/arm"
BACKUP="$WORK/props-original"
LIST="$WORK/installed-files.txt"

die() { echo "error: $*" >&2; exit 1; }
sh_root() { adbx -s "$SERIAL" shell "$@" | tr -d '\r'; }

need_phone() {
  sarvadrishti_running || die "phone is not running; start it with scripts/start.sh"
  timeout 10 "$ADB" connect "$SERIAL" >/dev/null 2>&1 || true
  [ "$(sh_root id -u)" = 0 ] || die "adb is not root; run: $ADB -s $SERIAL root"
  [ "$(sh_root getprop ro.build.version.sdk)" = 33 ] || die "expected Android 13 (SDK 33)"
  [ "$(sh_root uname -m)" = x86_64 ] || die "expected an x86_64 guest kernel"
}

# Repo zip ho to usme se system.zip nikaalo; phir pinned SHA-256 match karo — mismatch pe ruk jao.
payload() {
  [ -f "$ZIP" ] || die "not found: $ZIP"
  mkdir -p "$WORK"
  local sz="$ZIP"
  if unzip -l "$ZIP" 2>/dev/null | grep -q 'package/android12-14/system.zip'; then
    rm -rf "$WORK/pkg"; mkdir -p "$WORK/pkg"
    unzip -oq "$ZIP" '*/package/android12-14/system.zip' -d "$WORK/pkg"
    sz="$(find "$WORK/pkg" -name system.zip | head -1)"
  fi
  local got; got="$(sha256sum "$sz" | cut -d' ' -f1)"
  [ "$got" = "$PAYLOAD_SHA" ] || die "system.zip SHA-256 $got does not match the pinned $PAYLOAD_SHA"
  echo "payload    : $sz (SHA-256 pinned match)"
  PAYLOAD="$sz"
}

restart_phone() {
  echo "restarting : $(sarvadrishti_stop) shutdown"
  bash "$ROOT/scripts/start.sh"
}

case "$MODE" in
--check)
  payload; need_phone
  echo "phone      : root, SDK 33, x86_64; ABI list now: $(sh_root getprop ro.product.cpu.abilist)"
  echo "bridge     : $(sh_root getprop ro.dalvik.vm.native.bridge)"
  echo "check OK: nothing was written"
  ;;
--install)
  payload; need_phone
  [ "$(sh_root getprop ro.dalvik.vm.native.bridge)" = 0 ] || die "a native bridge is already configured"
  # Purane props ek hi baar backup — dobara install pe original overwrite na ho.
  if [ ! -d "$BACKUP" ]; then
    mkdir -p "$BACKUP"
    for p in "${PROPS[@]}"; do adbx -s "$SERIAL" pull "$p" "$(winpath "$BACKUP")/$(echo "${p#/}" | tr / _)" >/dev/null; done
    echo "backup     : $BACKUP"
  fi
  timeout 60 "$ADB" -s "$SERIAL" remount 2>&1 | tail -1
  rm -rf "$WORK/payload"; mkdir -p "$WORK/payload"
  unzip -oq "$PAYLOAD" -d "$WORK/payload"
  # libnb.so zip me symlink hai; Windows pe woh plain file ban jaata hai — device pe ln se banayenge.
  rm -f "$WORK/payload/system/lib64/libnb.so"
  (cd "$WORK/payload" && find system -type f | sed 's|^|/|' | sort) > "$LIST"
  echo /system/lib64/libnb.so >> "$LIST"
  adbx -s "$SERIAL" push "$(winpath "$WORK/payload/system")/." /system/ | tail -1
  # Permissions zip ke modes jaise: dirs 755, libs 644, executables 755; SELinux labels restore.
  sh_root '
    set -e
    chown -R root:root /system/lib64/arm64 /system/bin/arm64
    chmod 755 /system/lib64/arm64 /system/bin/arm64 /system/etc/binfmt_misc
    chmod 644 /system/lib64/arm64/* /system/lib64/libndk_translation*.so /system/etc/init/ndk_translation.rc \
      /system/etc/ld.config.arm*.txt /system/etc/cpuinfo.arm*.txt /system/etc/binfmt_misc/*
    chmod 755 /system/bin/arm64/linker64 /system/bin/arm64/app_process64 /system/bin/ndk_translation_program_runner_binfmt_misc_arm64
    ln -sf libndk_translation.so /system/lib64/libnb.so
    restorecon -R /system/lib64 /system/bin /system/etc >/dev/null 2>&1 || true
  '
  for f in "${!CORE[@]}"; do
    [ "$(sh_root sha256sum "$f" | cut -d' ' -f1)" = "${CORE[$f]}" ] || die "pushed file differs from pin: $f"
  done
  # Props: sirf arm64-v8a jodo (abilist32 khaali rehta hai — image me 32-bit userspace nahi hai).
  sh_root '
    set -e
    for f in /system/build.prop /vendor/build.prop /vendor/odm/etc/build.prop; do
      m=$(stat -c %a $f)
      sed -i -E "s/^(ro\.(system|vendor|odm)\.product\.cpu\.abilist(64)?)=x86_64$/\1=x86_64,arm64-v8a/" $f
      chmod $m $f
    done
    m=$(stat -c %a /system/build.prop)
    sed -i "s/^ro\.dalvik\.vm\.native\.bridge=0$/ro.dalvik.vm.native.bridge=libndk_translation.so/" /system/build.prop
    grep -q "^ro.dalvik.vm.isa.arm64=" /system/build.prop || printf "%s\n" \
      "# sarvadrishti arm-install.sh: libndk_translation" "ro.dalvik.vm.isa.arm64=x86_64" \
      "ro.enable.native.bridge.exec=1" "ro.enable.native.bridge.exec64=1" >> /system/build.prop
    chmod $m /system/build.prop
    sync
  '
  echo "installed  : $(wc -l < "$LIST") files; props written"
  # `sarvadrishti setup` khud restart karta hai (user ki settings ke disks ke saath).
  if [ "${SARVADRISHTI_NO_RESTART:-0}" = "1" ]; then exit 0; fi
  restart_phone
  bash "$0" --verify
  ;;
--verify)
  need_phone
  ok=1
  abi="$(sh_root getprop ro.product.cpu.abilist)"; echo "abilist    : $abi"
  [[ "$abi" == *arm64-v8a* ]] || ok=0
  br="$(sh_root getprop ro.dalvik.vm.native.bridge)"; echo "bridge     : $br"
  [ "$br" = libndk_translation.so ] || ok=0
  for f in "${!CORE[@]}"; do
    h="$(sh_root sha256sum "$f" 2>/dev/null | cut -d' ' -f1 || true)"
    if [ "$h" = "${CORE[$f]}" ]; then echo "core match : $f"; else echo "core FAIL  : $f"; ok=0; fi
  done
  bf="$(sh_root cat /proc/sys/fs/binfmt_misc/arm64_exe 2>/dev/null | head -1 || true)"; echo "binfmt     : ${bf:-not registered}"
  [ "$bf" = enabled ] || ok=0
  [ $ok = 1 ] && echo "verify OK (configuration only; run a real ARM64 app to prove runtime)" || { echo "verify FAILED"; exit 1; }
  ;;
--undo)
  need_phone
  [ -d "$BACKUP" ] || die "no property backup at $BACKUP"
  timeout 60 "$ADB" -s "$SERIAL" remount 2>&1 | tail -1
  for p in "${PROPS[@]}"; do
    m="$(sh_root stat -c %a "$p")"
    adbx -s "$SERIAL" push "$(winpath "$BACKUP")/$(echo "${p#/}" | tr / _)" "$p" >/dev/null
    sh_root chmod "$m" "$p"
  done
  [ -f "$LIST" ] && sh_root "rm -f $(tr '\n' ' ' < "$LIST"); rmdir /system/lib64/arm64 /system/bin/arm64 /system/etc/binfmt_misc 2>/dev/null; sync"
  echo "undone     : props restored, translator files removed"
  restart_phone
  ;;
*) die "unknown mode $MODE (use --check, --install, --verify, --undo)";;
esac
