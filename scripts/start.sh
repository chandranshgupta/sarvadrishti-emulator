#!/usr/bin/env bash
# Normal phone start: persistent disks (target/disks, including the private system.raw copy),
# RTX renderer, phone window, then `adb root` so /system edits work.
# Hinglish: ek command se phone chalu; band karne ke liye pill ka X (clean shutdown).
# Usage: scripts/start.sh [extra sarvadrishti flags, e.g. --vcpus 2]
set -u
. "$(dirname "$0")/lib.sh"
unset SARVADRISHTI_COW
export DISKS="$ROOT/target/disks"
mkdir -p "$ROOT/target/run"
sarvadrishti_running && { echo "sarvadrishti is already running (serial $SERIAL)"; exit 0; }
t0=$(now_ms)
sarvadrishti_start "$ROOT/target/run/phone.log" --memory-mb 3072 --gpu-gl host --window "$@"
ms=$(wait_boot "$SERIAL" "$t0" 400) || { echo "boot failed: $ms (log: target/run/phone.log)"; exit 1; }
timeout 30 "$ADB" -s "$SERIAL" root >/dev/null 2>&1; sleep 5
timeout 10 "$ADB" connect "$SERIAL" >/dev/null 2>&1
echo "phone ready in $((ms / 1000)) s"
echo "adb serial : $SERIAL"
echo "adb        : $ADB"
echo "root       : $(adbx -s "$SERIAL" shell id -u 2>/dev/null | tr -d '\r' | sed 's/^0$/yes/')"
