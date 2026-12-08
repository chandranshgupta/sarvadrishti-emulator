#!/usr/bin/env bash
# Fair comparison + low-end simulation + capability checks, sarvadrishti vs Android Emulator.
# Results: target/report/results.csv, caps.txt. See docs/benchmark-report.md.
#
#   fair    : sarvadrishti copy-on-write from pristine disks (= AVD -read-only), 3 runs
#   lowend  : both pinned to 2 host cores (affinity 0x3), 2 GB guest RAM, 2 runs each
#   caps    : host-loopback isolation probe + DNS visibility (1 run each)
set -u
. "$(dirname "$0")/lib.sh"
AVD="${AVD:-ama_dynamic_gold}"
EMU="$SDK/emulator/emulator.exe"
OUT="$ROOT/target/report"
mkdir -p "$OUT"
CSV="$OUT/results.csv"
[ -f "$CSV" ] || echo "scenario,run,boot_ms,app_start_ms,peak_host_mb" > "$CSV"
CAPS="$OUT/caps.txt"
export SARVADRISHTI_DISKS="$ROOT/target/disks/pristine" DISKS="$ROOT/target/disks/pristine" SARVADRISHTI_COW=1

app_start() {
  local s="$1" v=()
  for _ in 1 2 3; do
    adbx -s "$s" shell am force-stop com.android.settings >/dev/null 2>&1; sleep 1
    v+=("$(adbx -s "$s" shell am start -W -n com.android.settings/.Settings 2>/dev/null | tr -d '\r' | awk '/TotalTime/ {print $2}')")
    sleep 1
  done
  printf '%s\n' "${v[@]}" | grep -E '^[0-9]+$' | median
}

# Host loopback "secret" listener on 127.0.0.1:18080 (one connection per accept).
start_secret() {
  powershell.exe -NoProfile -Command "\$l=[Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback,18080); \$l.Start(); \$end=(Get-Date).AddMinutes(30); while((Get-Date) -lt \$end){ if(\$l.Pending()){ \$c=\$l.AcceptTcpClient(); \$w=[IO.StreamWriter]::new(\$c.GetStream()); \$w.Write('HOST-SECRET-42'); \$w.Flush(); \$c.Close() } else { Start-Sleep -Milliseconds 100 } }" >/dev/null 2>&1 &
  SECRET_PID=$!
  sleep 2
}

probe_host() { # serial -> "reachable" / "blocked"
  local r
  r=$(adbx -s "$1" shell 'printf "x" | timeout 6 toybox nc -w 4 10.0.2.2 18080' 2>/dev/null | tr -d '\r')
  [[ "$r" == *HOST-SECRET-42* ]] && echo reachable || echo blocked
}

run_sarvadrishti() { # scenario run mem affinity
  local sc="$1" i="$2" mem="$3" aff="$4" t0 ms a pk
  t0=$(now_ms); sarvadrishti_start "$OUT/${sc}_$i.log" --memory-mb "$mem" --dns-log "$(winpath "$OUT/${sc}_${i}_dns.txt")"
  [ "$aff" != "-" ] && pin_affinity sarvadrishti "$aff" >/dev/null
  ms=$(wait_boot "$SERIAL" "$t0" 400) || ms=TIMEOUT
  sleep 20; a=$(app_start "$SERIAL"); pk=$(peak_mb sarvadrishti)
  if [ "${CAPS_RUN:-0}" = "1" ]; then echo "sarvadrishti host-loopback (10.0.2.2:18080): $(probe_host "$SERIAL")" >> "$CAPS"; fi
  echo "$sc,$i,$ms,$a,$pk" >> "$CSV"; echo "$sc run $i: boot ${ms} ms, Settings ${a} ms, peak ${pk} MB"
  sarvadrishti_stop >/dev/null
  if [ "${CAPS_RUN:-0}" = "1" ]; then
    echo "sarvadrishti DNS domains seen during boot: $(wc -l < "$OUT/${sc}_${i}_dns.txt" 2>/dev/null || echo 0) (file ${sc}_${i}_dns.txt)" >> "$CAPS"
    grep -a "^nat " "$OUT/${sc}_$i.log" >> "$CAPS"
  fi
}

run_avd() { # scenario run affinity args...
  local sc="$1" i="$2" aff="$3"; shift 3
  local t0 ms a pk serial=emulator-5554
  t0=$(now_ms)
  "$EMU" -avd "$AVD" -no-snapshot -no-window -no-audio -no-boot-anim -read-only -no-metrics "$@" > "$OUT/${sc}_$i.log" 2>&1 &
  [ "$aff" != "-" ] && { pin_affinity emulator "$aff" >/dev/null; pin_affinity qemu-system-x86_64-headless "$aff" >/dev/null; }
  ms=$(wait_boot "$serial" "$t0" 500) || ms=TIMEOUT
  sleep 20; a=$(app_start "$serial"); pk=$(( $(peak_mb qemu-system-x86_64-headless) + $(peak_mb emulator) ))
  if [ "${CAPS_RUN:-0}" = "1" ]; then echo "AVD  host-loopback (10.0.2.2:18080): $(probe_host "$serial")" >> "$CAPS"; fi
  echo "$sc,$i,$ms,$a,$pk" >> "$CSV"; echo "$sc run $i: boot ${ms} ms, Settings ${a} ms, peak ${pk} MB"
  adbx -s "$serial" emu kill >/dev/null 2>&1
  for _ in $(seq 1 30); do tasklist 2>/dev/null | grep -qiE '^(emulator|qemu-system)' || break; sleep 1; done
  taskkill //IM qemu-system-x86_64-headless.exe //F >/dev/null 2>&1; taskkill //IM emulator.exe //F >/dev/null 2>&1
  sleep 3
}

sarvadrishti_running && { echo "stop sarvadrishti first"; exit 2; }
: > "$CAPS"
start_secret
# fair baseline (+ capability probe on run 1)
CAPS_RUN=1 run_sarvadrishti sarvadrishti_fair 1 3072 -
for i in 2 3; do run_sarvadrishti sarvadrishti_fair "$i" 3072 -; done
CAPS_RUN=1 run_avd avd_caps 1 -
# low-end simulation: 2 host cores, 2 GB guest
for i in 1 2; do run_sarvadrishti sarvadrishti_lowend "$i" 2048 3; done
for i in 1 2; do run_avd avd_lowend "$i" 3 -cores 2 -memory 2048 -gpu swiftshader_indirect; done
kill "$SECRET_PID" 2>/dev/null
echo; cat "$CAPS"
