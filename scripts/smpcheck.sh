#!/usr/bin/env bash
# SMP proof test: sarvadrishti ko --vcpus N se boot karo aur guest + host dono taraf se saboot lo
# ki extra vCPUs sach me kaam kar rahe hain (fake nahi):
#   1. kernel log: "smpboot: Total of N processors activated"
#   2. guest: nproc, /sys/.../cpu/online
#   3. load test: guest me N busy loops 10 s, /proc/stat se har CPU ka busy-time delta
#   4. host: sarvadrishti.exe ka CPU time delta 10 s me (N cores ~ N*100%)
# Usage: scripts/smpcheck.sh [vcpus=2]
set -u
. "$(dirname "$0")/lib.sh"
N="${1:-2}"
OUT="$ROOT/target/smp"; mkdir -p "$OUT"
LOG="$OUT/boot_v${N}.log"
export SARVADRISHTI_COW=1 SARVADRISHTI_DISKS="$ROOT/target/disks/pristine" DISKS="$ROOT/target/disks/pristine"
sarvadrishti_running && { echo "stop sarvadrishti first"; exit 2; }

sh_() { adbx -s "$SERIAL" shell "$@" 2>/dev/null | tr -d '\r'; }
host_cpu_ms() { # sarvadrishti.exe ka total CPU time (ms)
  powershell.exe -NoProfile -Command "\$p=Get-Process sarvadrishti -ErrorAction SilentlyContinue; if(\$p){[int64]\$p.TotalProcessorTime.TotalMilliseconds}" 2>/dev/null | tr -d '\r'
}
# /proc/stat: cpuK ke busy jiffies (user+nice+system+irq+softirq)
busy() { sh_ cat /proc/stat | awk '/^cpu[0-9]/ {print $1, $2+$3+$4+$7+$8}'; }

t0=$(now_ms); sarvadrishti_start "$LOG" --memory-mb 3072 --vcpus "$N"
ms=$(wait_boot "$SERIAL" "$t0" 400) || { echo "boot: FAILED ($ms)"; tail -30 "$LOG"; sarvadrishti_stop >/dev/null; exit 1; }
echo "boot                   : ${ms} ms (vcpus $N)"
echo "kernel smpboot         : $(grep -a -o 'smpboot: Total of [0-9]* processors activated' "$LOG" | head -1)"
echo "guest nproc            : $(sh_ nproc)"
echo "guest cpu online       : $(sh_ cat /sys/devices/system/cpu/online)"

sleep 15  # boot ke baad ka background kaam thoda shant ho
b1=$(busy); h1=$(host_cpu_ms); w1=$(now_ms)
# N busy loops; toybox `yes` har CPU par ek
sh_ "for i in \$(seq 1 $N); do (timeout 10 yes > /dev/null &) ; done; sleep 11"
b2=$(busy); h2=$(host_cpu_ms); w2=$(now_ms)
echo "guest per-CPU busy jiffies in load window (100 = 1 s):"
paste <(echo "$b1") <(echo "$b2") | awk '{printf "  %-5s %6d\n", $1, $4-$2}'
echo "host sarvadrishti CPU          : $(( (h2 - h1) * 100 / (w2 - w1) ))% of one core over $(( (w2 - w1) / 1000 )) s"
a=$(sh_ am start -W -n com.android.settings/.Settings | awk '/TotalTime/ {print $2}')
echo "settings cold start    : ${a:-n/a} ms"
sarvadrishti_stop >/dev/null
grep -a "^vcpu[0-9]* runs" "$LOG"
