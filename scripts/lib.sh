#!/usr/bin/env bash
# Shared helpers for sarvadrishti test/bench scripts (Git Bash on Windows).
# Every adb call is time-boxed: a hung `adb connect` must never stall a run.

SDK="${ANDROID_SDK_ROOT:-$LOCALAPPDATA/Android/Sdk}"
SDK="${SDK//\\//}"
ADB="$SDK/platform-tools/adb.exe"
IMG="${SARVADRISHTI_IMG:-$SDK/system-images/android-33/google_apis/x86_64}"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DISKS="${SARVADRISHTI_DISKS:-$ROOT/target/disks}"
SARVADRISHTI="${SARVADRISHTI_BIN:-$ROOT/target/release/sarvadrishti.exe}"
ADB_PORT="${SARVADRISHTI_ADB_PORT:-5556}"
SERIAL="127.0.0.1:$ADB_PORT"
VBMETA="androidboot.vbmeta.size=6592 androidboot.vbmeta.hash_alg=sha256 androidboot.vbmeta.digest=cc2acf6c582b63336b71fe51ed136e1a7a577e9e868ae7ba916ef6b3965324e5"

now_ms() { echo $(( $(date +%s%N) / 1000000 )); }

adbx() { MSYS_NO_PATHCONV=1 timeout "${ADB_TIMEOUT:-30}" "$ADB" "$@"; }

# Hamara phone = jo process humare adb port (ADB_PORT) par LISTEN kar raha hai. Doosre sarvadrishti
# processes (parallel sessions/tests, alag port) ko na dekho, na maaro.
sarvadrishti_pid() { netstat -ano 2>/dev/null | tr -d '' | awk -v p="127.0.0.1:$ADB_PORT" '$2==p && $4=="LISTENING" {print $5; exit}'; }
sarvadrishti_running() { [ -n "$(sarvadrishti_pid)" ]; }

# sarvadrishti_start <log> [extra args]  -> launches in background
sarvadrishti_start() {
  local log="$1"; shift
  # SARVADRISHTI_COW=1: data disks copy-on-write (every run starts identical; nothing is saved).
  local DMODE="--disk-rw"; [ "${SARVADRISHTI_COW:-0}" = "1" ] && DMODE="--disk"
  # System disk: persistent mode me apni private copy ($DISKS/system.raw) agar hai — usme
  # `adb remount` ka metadata/overlay state aur /system changes (jaise ARM translation) bachte
  # hain. COW/test runs hamesha Google ka original SDK image (read-only) use karte hain.
  local SYSDISK=(--disk "$IMG/system.img")
  if [ "${SARVADRISHTI_COW:-0}" != "1" ] && [ -f "$DISKS/system.raw" ]; then SYSDISK=(--disk-rw "$DISKS/system.raw"); fi
  "$SARVADRISHTI" boot "$IMG/kernel-ranchu" "$IMG/ramdisk.img" --bootconfig --gpu gfxstream \
    --cmdline "console=ttyS0,115200 earlyprintk=serial,ttyS0 nokaslr 8250.nr_uarts=1 printk.devkmsg=on $VBMETA androidboot.verifiedbootstate=orange androidboot.qemu=1" \
    "${SYSDISK[@]}" $DMODE "$DISKS/encryptionkey.raw" $DMODE "$DISKS/userdata.raw" $DMODE "$DISKS/cache.raw" \
    --adb-port "$ADB_PORT" --max-exits 9000000000 --seconds 3600 "$@" > "$log" 2>&1 &
}

# wait_boot <serial> <t0_ms> <limit_s>  -> prints ms to boot_completed or fails
wait_boot() {
  local serial="$1" t0="$2" limit="${3:-300}"
  timeout 10 "$ADB" start-server >/dev/null 2>&1
  # Fail fast: a VM that already exited (kernel panic, crash) must not cost the full timeout.
  local proc="sarvadrishti.exe"; [[ "$serial" != 127.0.0.1:* ]] && proc="emulator.exe"
  while :; do
    local el=$(( $(now_ms) - t0 ))
    [ $el -gt $(( limit * 1000 )) ] && { echo "TIMEOUT"; return 1; }
    if [ $el -gt 5000 ]; then
      if [ "$proc" = "sarvadrishti.exe" ]; then sarvadrishti_running || { echo "VM_EXITED"; return 1; }
      elif ! tasklist 2>/dev/null | grep -qi "^$proc"; then echo "VM_EXITED"; return 1; fi
    fi
    [[ "$serial" == 127.0.0.1:* ]] && timeout 4 "$ADB" connect "$serial" >/dev/null 2>&1
    if MSYS_NO_PATHCONV=1 timeout 4 "$ADB" -s "$serial" shell getprop sys.boot_completed 2>/dev/null | grep -q 1; then
      echo $(( $(now_ms) - t0 )); return 0
    fi
    sleep 0.2
  done
}

# Clean ACPI power-off of sarvadrishti; returns "clean" / "forced".
sarvadrishti_stop() {
  adbx -s "$SERIAL" shell reboot -p >/dev/null 2>&1
  for _ in $(seq 1 45); do sarvadrishti_running || { echo clean; return; }; sleep 1; done
  local pid; pid="$(sarvadrishti_pid)"
  [ -n "$pid" ] && taskkill //PID "$pid" //F >/dev/null 2>&1
  echo forced
}

median() { sort -n | awk '{a[NR]=$1} END {if (NR==0) {print "n/a"} else if (NR%2) {print a[(NR+1)/2]} else {print (a[NR/2]+a[NR/2+1])/2}}'; }

# Host path for Windows adb.exe (MSYS_NO_PATHCONV disables automatic conversion).
winpath() { cygpath -m "$1"; }

# pin_affinity <process-name-without-.exe> <mask>: wait up to 20 s for it, then set CPU affinity.
pin_affinity() {
  powershell.exe -NoProfile -Command "\$end=(Get-Date).AddSeconds(20); do { \$p=Get-Process -Name '$1' -ErrorAction SilentlyContinue; if (\$p) { \$p | ForEach-Object { \$_.ProcessorAffinity=$2 }; 'pinned'; break }; Start-Sleep -Milliseconds 100 } while ((Get-Date) -lt \$end)" 2>/dev/null | tr -d '\r'
}

# peak_mb <process-name-without-.exe>: peak working set in MB, summed over instances.
peak_mb() {
  powershell.exe -NoProfile -Command "\$s=(Get-Process -Name '$1' -ErrorAction SilentlyContinue | Measure-Object PeakWorkingSet64 -Sum).Sum; [int](\$s/1MB)" 2>/dev/null | tr -d '\r'
}
