#!/usr/bin/env bash
# CPU-matched sweep: guest vCPUs x host cores, sarvadrishti vs AVD. Method: docs/benchmark-method.md
# Usage: scripts/cores.sh [runs=3] [guest_vcpus="1 2 4"] [host_cores="1 2 4 6"]
set -u
. "$(dirname "$0")/lib.sh"
RUNS="${1:-3}"
GUEST="${2:-1 2 4}"
HOSTC="${3:-1 2 4 6}"
GRAM=3072                       # same guest RAM on both sides, set explicitly
AVD="${AVD:-ama_dynamic_gold}"
EMU="$SDK/emulator/emulator.exe"
OUT="$ROOT/target/cores"
mkdir -p "$OUT"
CSV="$OUT/results.csv"
[ -f "$CSV" ] || echo "engine,guest_vcpus,host_cores,host_mask,guest_ram_mb,run,boot_ms,app_start_ms,peak_host_mb,note" > "$CSV"
export SARVADRISHTI_DISKS="$ROOT/target/disks/pristine" DISKS="$ROOT/target/disks/pristine" SARVADRISHTI_COW=1

# host_cores N -> affinity mask of the N lowest logical CPUs (hex)
mask_of() { printf '0x%X' $(( (1 << $1) - 1 )); }

# verify the mask was really applied; prints the readback
verify_mask() { # process-name expected-mask
  powershell.exe -NoProfile -Command "\$p=Get-Process -Name '$1' -ErrorAction SilentlyContinue | Select-Object -First 1; if(\$p){ '{0:X}' -f [int64]\$p.ProcessorAffinity }" 2>/dev/null | tr -d '\r'
}

app_start() {
  local s="$1" v=()
  for _ in 1 2 3; do
    adbx -s "$s" shell am force-stop com.android.settings >/dev/null 2>&1; sleep 1
    v+=("$(adbx -s "$s" shell am start -W -n com.android.settings/.Settings 2>/dev/null | tr -d '\r' | awk '/TotalTime/ {print $2}')")
    sleep 1
  done
  printf '%s\n' "${v[@]}" | grep -E '^[0-9]+$' | median
}

row() { echo "$1,$2,$3,$4,$GRAM,$5,$6,$7,$8,$9" >> "$CSV"; }

run_sarvadrishti() { # guest_vcpus host_cores run
  local g="$1" h="$2" i="$3" m t0 ms a pk
  m=$(mask_of "$h")
  t0=$(now_ms)
  # SMP: guest vCPUs ab --vcpus se (AVD ke -cores jaisa)
  sarvadrishti_start "$OUT/sarvadrishti_g${g}_h${h}_$i.log" --memory-mb "$GRAM" --vcpus "$g"
  pin_affinity sarvadrishti "$m" >/dev/null
  local got; got=$(verify_mask sarvadrishti "$m")
  ms=$(wait_boot "$SERIAL" "$t0" 400) || true  # wait_boot already printed TIMEOUT or VM_EXITED
  sleep 20; a=$(app_start "$SERIAL"); pk=$(peak_mb sarvadrishti)
  row sarvadrishti "$g" "$h" "$m" "$i" "$ms" "$a" "$pk" "mask readback ${got:-none}"
  echo "sarvadrishti guest=$g host=$h run $i: boot ${ms} ms, Settings ${a} ms, peak ${pk} MB (mask ${got:-none})"
  sarvadrishti_stop >/dev/null
}

run_avd() { # guest_vcpus host_cores run
  local g="$1" h="$2" i="$3" m t0 ms a pk serial=emulator-5554 got
  m=$(mask_of "$h")
  t0=$(now_ms)
  "$EMU" -avd "$AVD" -cores "$g" -memory "$GRAM" -no-snapshot -no-window -no-audio -no-boot-anim \
    -read-only -no-metrics -gpu swiftshader_indirect > "$OUT/avd_g${g}_h${h}_$i.log" 2>&1 &
  pin_affinity emulator "$m" >/dev/null; pin_affinity qemu-system-x86_64-headless "$m" >/dev/null
  got=$(verify_mask qemu-system-x86_64-headless "$m")
  ms=$(wait_boot "$serial" "$t0" 500) || true  # wait_boot already printed TIMEOUT or VM_EXITED
  sleep 20; a=$(app_start "$serial")
  pk=$(( $(peak_mb qemu-system-x86_64-headless) + $(peak_mb emulator) ))
  row avd "$g" "$h" "$m" "$i" "$ms" "$a" "$pk" "mask readback ${got:-none}"
  echo "avd guest=$g host=$h run $i: boot ${ms} ms, Settings ${a} ms, peak ${pk} MB (mask ${got:-none})"
  adbx -s "$serial" emu kill >/dev/null 2>&1
  for _ in $(seq 1 30); do tasklist 2>/dev/null | grep -qiE '^(emulator|qemu-system)' || break; sleep 1; done
  taskkill //IM qemu-system-x86_64-headless.exe //F >/dev/null 2>&1; taskkill //IM emulator.exe //F >/dev/null 2>&1
  tasklist 2>/dev/null | grep -qiE '^(emulator|qemu-system)' && { echo "ABORT: emulator still alive"; exit 3; }
  sleep 3
}

sarvadrishti_running && { echo "stop sarvadrishti first"; exit 2; }
# Resume: skip any engine/cell/run already in the CSV (rows are kept across pauses).
have_row() { grep -qE "^$1,$2,$3,[^,]*,[^,]*,$4," "$CSV"; }
for g in $GUEST; do
  for h in $HOSTC; do
    for i in $(seq 1 "$RUNS"); do
      have_row sarvadrishti "$g" "$h" "$i" || run_sarvadrishti "$g" "$h" "$i"
      have_row avd "$g" "$h" "$i" || run_avd "$g" "$h" "$i"
    done
  done
done

echo
echo "| Engine | Guest vCPUs | Host cores | Boot median (min–max) | Settings median | Peak host MB | Failed boots |"
echo "|---|---|---|---|---|---|---|"
for e in sarvadrishti avd; do for g in $GUEST; do for h in $HOSTC; do
  b=$(awk -F, -v e=$e -v g=$g -v h=$h '$1==e && $2==g && $3==h && $7 ~ /^[0-9]+$/ {print $7}' "$CSV")
  a=$(awk -F, -v e=$e -v g=$g -v h=$h '$1==e && $2==g && $3==h && $8 ~ /^[0-9.]+$/ {print $8}' "$CSV")
  p=$(awk -F, -v e=$e -v g=$g -v h=$h '$1==e && $2==g && $3==h && $9 ~ /^[0-9]+$/ {print $9}' "$CSV" | median)
  fl=$(awk -F, -v e=$e -v g=$g -v h=$h '$1==e && $2==g && $3==h && $7 !~ /^[0-9]+$/ && $10 !~ /single vCPU/ {n++} END {print n+0}' "$CSV")
  if [ -z "$b" ]; then echo "| $e | $g | $h | n/a | n/a | n/a | $fl |"; continue; fi
  echo "| $e | $g | $h | $(echo "$b" | median) ms ($(echo "$b" | sort -n | head -1)–$(echo "$b" | sort -n | tail -1)) | $(echo "$a" | median) ms | ${p:-n/a} | $fl |"
done; done; done
