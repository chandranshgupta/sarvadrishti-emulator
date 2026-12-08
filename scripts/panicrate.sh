#!/usr/bin/env bash
# Boot-reliability test: N cold boots per host-core setting, classify each result.
# Hinglish: har boot ek-ek karke chalta hai (ek VM ek time par, PC crash na ho).
#   booted  = sys.boot_completed aaya
#   panic   = guest kernel panic log me mila
#   exited  = VM beech me band ho gaya (panic ke bina)
#   timeout = limit tak boot nahi hua
# Usage: scripts/panicrate.sh [boots=10] [host_cores="1 4"]
set -u
. "$(dirname "$0")/lib.sh"
BOOTS="${1:-10}"
HOSTC="${2:-1 4}"
OUT="$ROOT/target/panic"
mkdir -p "$OUT"
CSV="$OUT/results.csv"
[ -f "$CSV" ] || echo "host_cores,run,result,boot_ms" > "$CSV"
export SARVADRISHTI_COW=1 SARVADRISHTI_DISKS="$ROOT/target/disks/pristine" DISKS="$ROOT/target/disks/pristine"

sarvadrishti_running && { echo "stop sarvadrishti first"; exit 2; }
for h in $HOSTC; do
  m=$(printf '0x%X' $(( (1 << h) - 1 )))
  for i in $(seq 1 "$BOOTS"); do
    log="$OUT/h${h}_run${i}.log"
    t0=$(now_ms); sarvadrishti_start "$log" --memory-mb 3072
    pin_affinity sarvadrishti "$m" >/dev/null
    r=$(wait_boot "$SERIAL" "$t0" 400); rc=$?
    if [ $rc -eq 0 ]; then res=booted
    elif grep -aq "Kernel panic" "$log" 2>/dev/null; then res=panic
    elif [ "$r" = "VM_EXITED" ]; then res=exited
    else res=timeout; fi
    echo "$h,$i,$res,$([ $rc -eq 0 ] && echo "$r" || echo "")" >> "$CSV"
    echo "host=$h run=$i: $res ${r}"
    sarvadrishti_stop >/dev/null
  done
done
echo; echo "| host cores | booted | panic | exited | timeout |"; echo "|---|---|---|---|---|"
for h in $HOSTC; do
  b=$(awk -F, -v h=$h '$1==h && $3=="booted"' "$CSV" | wc -l); p=$(awk -F, -v h=$h '$1==h && $3=="panic"' "$CSV" | wc -l)
  x=$(awk -F, -v h=$h '$1==h && $3=="exited"' "$CSV" | wc -l); t=$(awk -F, -v h=$h '$1==h && $3=="timeout"' "$CSV" | wc -l)
  echo "| $h | $b | $p | $x | $t |"
done
