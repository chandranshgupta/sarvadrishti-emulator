#!/usr/bin/env bash
# sarvadrishti vs Android Emulator (AVD) benchmark, same machine, same system image.
#
# Method (Google's qemu-android scripts/boottime.py approach):
#   - clock starts at process launch; poll `getprop sys.boot_completed` every 0.2 s
#   - true cold boot (AVD: -no-snapshot; sarvadrishti has no snapshots)
#   - after boot + 20 s settle: Settings app cold start via `am start -W` (TotalTime),
#     force-stop between runs
#   - N runs per configuration, report median + min/max
# The AVD runs with -read-only so its disk images are never modified.
#
# Usage: scripts/bench.sh [runs=3] [avd=ama_dynamic_gold]
set -u
. "$(dirname "$0")/lib.sh"
RUNS="${1:-3}"
AVD="${2:-ama_dynamic_gold}"
EMU="$SDK/emulator/emulator.exe"
OUT="$ROOT/target/bench"
mkdir -p "$OUT"
CSV="$OUT/results.csv"
echo "config,run,boot_ms,app_start_ms" > "$CSV"

app_start() { # serial -> median TotalTime of 3 Settings cold starts
  local s="$1" v=()
  for _ in 1 2 3; do
    adbx -s "$s" shell am force-stop com.android.settings >/dev/null 2>&1; sleep 1
    v+=("$(adbx -s "$s" shell am start -W -n com.android.settings/.Settings 2>/dev/null | tr -d '\r' | awk '/TotalTime/ {print $2}')")
    sleep 1
  done
  printf '%s\n' "${v[@]}" | grep -E '^[0-9]+$' | median
}

run_sarvadrishti() {
  local i="$1" t0 ms a
  t0=$(now_ms); sarvadrishti_start "$OUT/sarvadrishti_$i.log"
  ms=$(wait_boot "$SERIAL" "$t0" 400) || ms=TIMEOUT
  sleep 20; a=$(app_start "$SERIAL")
  echo "sarvadrishti,$i,$ms,$a" >> "$CSV"; echo "sarvadrishti run $i: boot ${ms} ms, Settings ${a} ms"
  sarvadrishti_stop >/dev/null
}

run_avd() { # name extra-args...
  local name="$1" i="$2"; shift 2
  local t0 ms a serial=emulator-5554
  t0=$(now_ms)
  "$EMU" -avd "$AVD" -no-snapshot -no-window -no-audio -no-boot-anim -read-only -no-metrics "$@" > "$OUT/${name}_$i.log" 2>&1 &
  ms=$(wait_boot "$serial" "$t0" 400) || ms=TIMEOUT
  sleep 20; a=$(app_start "$serial")
  echo "$name,$i,$ms,$a" >> "$CSV"; echo "$name run $i: boot ${ms} ms, Settings ${a} ms"
  adbx -s "$serial" emu kill >/dev/null 2>&1
  for _ in $(seq 1 30); do tasklist 2>/dev/null | grep -qiE '^(emulator|qemu-system)' || break; sleep 1; done
  taskkill //IM qemu-system-x86_64.exe //F >/dev/null 2>&1; taskkill //IM emulator.exe //F >/dev/null 2>&1
  sleep 3
}

sarvadrishti_running && { echo "stop sarvadrishti first"; exit 2; }
for i in $(seq 1 "$RUNS"); do run_sarvadrishti "$i"; done
for i in $(seq 1 "$RUNS"); do run_avd avd_default "$i"; done
for i in $(seq 1 "$RUNS"); do run_avd avd_matched "$i" -cores 1 -memory 3072 -gpu swiftshader_indirect; done

echo
echo "| Config | Cold boot median (min–max) | Settings cold start median |"
echo "|---|---|---|"
for c in sarvadrishti avd_default avd_matched; do
  b=$(awk -F, -v c=$c '$1==c && $3 ~ /^[0-9]+$/ {print $3}' "$CSV")
  a=$(awk -F, -v c=$c '$1==c && $4 ~ /^[0-9.]+$/ {print $4}' "$CSV")
  echo "| $c | $(echo "$b" | median) ms ($(echo "$b" | sort -n | head -1)–$(echo "$b" | sort -n | tail -1)) | $(echo "$a" | median) ms |"
done
