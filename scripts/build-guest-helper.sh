#!/usr/bin/env bash
# `crates/sarvadrishti-cli/guest/SarvadrishtiApps.java` -> `sarvadrishti-apps.dex` (sarvadrishti.exe me embed hota hai).
# Sirf tab chalao jab Java file badle. Chahiye: JDK (Android Studio ka jbr), SDK build-tools + platform.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SDK="${ANDROID_SDK_ROOT:-$LOCALAPPDATA/Android/Sdk}"; SDK="${SDK//\\//}"
GUEST="$ROOT/crates/sarvadrishti-cli/guest"
JAVAC="${JAVAC:-/c/Program Files/Android/Android Studio/jbr/bin/javac.exe}"
export JAVA_HOME="${JAVA_HOME:-C:\\Program Files\\Android\\Android Studio\\jbr}"
JAR="$(ls -d "$SDK"/platforms/android-*/android.jar | sort -V | tail -1)"
D8="$(ls -d "$SDK"/build-tools/*/d8.bat | sort -V | tail -1)"
OUT="$(mktemp -d)"
trap 'rm -rf "$OUT"' EXIT
"$JAVAC" -nowarn -source 8 -target 8 -classpath "$(cygpath -m "$JAR")" -d "$(cygpath -m "$OUT")" "$(cygpath -m "$GUEST/SarvadrishtiApps.java")"
"$D8" --min-api 33 --lib "$(cygpath -m "$JAR")" --output "$(cygpath -m "$OUT")" "$(cygpath -m "$OUT")"/*.class
cp "$OUT/classes.dex" "$GUEST/sarvadrishti-apps.dex"
ls -la "$GUEST/sarvadrishti-apps.dex"
