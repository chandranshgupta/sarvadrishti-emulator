#!/usr/bin/env bash
# scrcpy (Apache-2.0) ko official GitHub release se laao — har app ki alag window isi se banti hai.
# Version aur SHA-256 pinned. Download se pehle poochta hai. Git Bash me chalao.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VER=v5.0.1
ZIP="scrcpy-win64-$VER.zip"
SHA=b12a2c4ee8be317422451fc7dcf8ee20a71b5ea7ef9ad73ddd825a25316227a5
URL="https://github.com/Genymobile/scrcpy/releases/download/$VER/$ZIP"
DL="$ROOT/local-assets/scrcpy-download"
OUT="$ROOT/local-assets/scrcpy"

if [ -f "$OUT/scrcpy-win64-$VER/scrcpy.exe" ]; then echo "scrcpy $VER already installed"; exit 0; fi
mkdir -p "$DL"
SRC="${1:-$DL/$ZIP}"   # pehle se download ki hui zip ka path de sakte ho
if [ ! -f "$SRC" ]; then
  echo "Will download $ZIP (11.3 MB) from $URL"
  read -r -p "Download now? [y/N] " a; [[ "$a" =~ ^[yY]$ ]] || exit 1
  curl -sSL --fail --retry 3 -o "$SRC" "$URL" || {
    echo "curl failed; trying GitHub CLI"; gh release download "$VER" -R Genymobile/scrcpy -p "$ZIP" -D "$DL" --clobber; SRC="$DL/$ZIP"; }
fi
got="$(sha256sum "$SRC" | cut -d' ' -f1)"
[ "$got" = "$SHA" ] || { echo "SHA-256 mismatch: $got (expected $SHA). Not installing."; exit 1; }
mkdir -p "$OUT" && unzip -q -o "$SRC" -d "$OUT"
echo "installed: $OUT/scrcpy-win64-$VER"
