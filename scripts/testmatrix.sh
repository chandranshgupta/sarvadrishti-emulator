#!/usr/bin/env bash
# sarvadrishti functional test matrix: boots, checks every subsystem, reboots for persistence.
# Usage: scripts/testmatrix.sh [out_dir]
set -u
. "$(dirname "$0")/lib.sh"
OUT="${1:-$ROOT/target/testmatrix}"
mkdir -p "$OUT"
declare -a RESULTS=()
pass() { RESULTS+=("PASS | $1 | $2"); echo "PASS  $1  ($2)"; }
fail() { RESULTS+=("FAIL | $1 | $2"); echo "FAIL  $1  ($2)"; }
sh_() { adbx -s "$SERIAL" shell "$@" 2>/dev/null | tr -d '\r'; }

sarvadrishti_running && { echo "sarvadrishti already running; stop it first"; exit 2; }

# ---- boot 1
t0=$(now_ms); sarvadrishti_start "$OUT/boot1.log"
ms=$(wait_boot "$SERIAL" "$t0" 300) && [ "$ms" -le 120000 ] && pass "Cold boot" "${ms} ms to sys.boot_completed" || fail "Cold boot" "$ms"
sleep 10

# adb install
r=$(ADB_TIMEOUT=180 adbx -s "$SERIAL" install -r "$(winpath "$ROOT/samples/Shell.apk")" 2>&1 | tail -1 | tr -d '\r')
[ "$r" = "Success" ] && pass "adb install" "Shell.apk" || fail "adb install" "$r"

# push/pull integrity
dd if=/dev/urandom of="$OUT/rand.bin" bs=1M count=32 2>/dev/null
ADB_TIMEOUT=120 adbx -s "$SERIAL" push "$(winpath "$OUT/rand.bin")" /data/local/tmp/tm.bin >/dev/null 2>&1
l=$(sha256sum "$OUT/rand.bin" | cut -c1-64); g=$(sh_ sha256sum /data/local/tmp/tm.bin | cut -c1-64)
[ "$l" = "$g" ] && pass "adb push 32 MB" "sha256 match" || fail "adb push 32 MB" "host $l guest $g"
ADB_TIMEOUT=120 adbx -s "$SERIAL" pull /data/local/tmp/tm.bin "$(winpath "$OUT/back.bin")" >/dev/null 2>&1
[ "$(sha256sum "$OUT/back.bin" | cut -c1-64)" = "$l" ] && pass "adb pull 32 MB" "sha256 match" || fail "adb pull 32 MB" "mismatch"

# display + GPU
sh_ input keyevent KEYCODE_WAKEUP; sleep 2
ADB_TIMEOUT=60 adbx -s "$SERIAL" exec-out screencap -p > "$OUT/screen.png"
sz=$(stat -c %s "$OUT/screen.png" 2>/dev/null || echo 0)
[ "$sz" -gt 20000 ] && pass "Screencap" "${sz} B PNG" || fail "Screencap" "${sz} B"
gl=$(sh_ dumpsys SurfaceFlinger | grep -m1 "GLES:" )
echo "$gl" | grep -q "Android Emulator OpenGL ES Translator" && pass "GPU renderer" "gfxstream GLES" || fail "GPU renderer" "${gl:-none}"

# input device
ev=$(sh_ getevent -lp)
echo "$ev" | grep -q virtio_input_multi_touch_1 && echo "$ev" | grep -q INPUT_PROP_DIRECT && pass "Touchscreen" "direct multitouch registered" || fail "Touchscreen" "not registered"

# network
r=$(sh_ 'printf "GET /generate_204 HTTP/1.0\r\nHost: connectivitycheck.gstatic.com\r\n\r\n" | timeout 12 toybox nc -w 8 connectivitycheck.gstatic.com 80 | head -1')
echo "$r" | grep -q "204" && pass "Internet (DNS + HTTP)" "generate_204" || fail "Internet (DNS + HTTP)" "${r:-no reply}"
v=$(sh_ dumpsys connectivity | grep -c "IS_VALIDATED")
[ "$v" -gt 0 ] && pass "Android network validation" "IS_VALIDATED" || fail "Android network validation" "not validated"

# clock
gy=$(sh_ date -u +%s); hy=$(date -u +%s); d=$(( gy > hy ? gy - hy : hy - gy ))
[ "$d" -lt 300 ] && pass "Guest clock" "off by ${d} s" || fail "Guest clock" "off by ${d} s"

# app launch
tt=$(sh_ am start -W -n com.android.settings/.Settings | grep TotalTime | awk '{print $2}')
[ -n "$tt" ] && pass "App launch (Settings)" "TotalTime ${tt} ms" || fail "App launch (Settings)" "no TotalTime"

# crash count
c=$(sh_ logcat -d -b crash | grep -c "Fatal signal")
[ "$c" -eq 0 ] && pass "Native crashes" "0 since boot" || fail "Native crashes" "$c (see logcat -b crash)"

# persistence marker + clean shutdown
M="tm-$(date +%s)"; sh_ "echo $M > /data/local/tmp/tm_marker; sync"; sleep 3
s=$(sarvadrishti_stop)
[ "$s" = "clean" ] && grep -aq "guest powered off" "$OUT/boot1.log" && pass "Clean shutdown" "ACPI S5" || fail "Clean shutdown" "$s"

# ---- boot 2
t0=$(now_ms); sarvadrishti_start "$OUT/boot2.log"
ms=$(wait_boot "$SERIAL" "$t0" 300) && pass "Reboot" "${ms} ms" || fail "Reboot" "$ms"
got=$(sh_ cat /data/local/tmp/tm_marker)
[ "$got" = "$M" ] && pass "Persistence across reboot" "marker intact" || fail "Persistence across reboot" "got '${got}'"
sarvadrishti_stop >/dev/null

echo
echo "| Result | Check | Detail |"
echo "|---|---|---|"
for r in "${RESULTS[@]}"; do echo "| $r |"; done
printf '%s\n' "${RESULTS[@]}" | grep -c '^FAIL' | { read n; echo; echo "failures: $n"; exit $(( n > 0 )); }
