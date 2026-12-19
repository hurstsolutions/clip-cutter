#!/usr/bin/env bash
# Re-sign the sidecars inside a built ClipCutter.app with per-binary
# entitlements, then re-seal the app. macOS only (needs codesign).
#
#   scripts/macos-sign-sidecars.sh path/to/ClipCutter.app [identity]
#
# Why: tauri-bundler 2.11 signs every externalBin and the app with the same
# command, `codesign --force -s <identity> --options runtime [--entitlements
# <bundle.macOS.entitlements>]` (tauri-macos-sign Keychain::sign), also for the
# ad-hoc identity "-". That turns on the hardened runtime for every sidecar and
# replaces the entitlements they shipped with, so deno's V8 can no longer JIT and
# the PyInstaller yt-dlp can no longer load its unpacked libpython. One shared
# entitlements file would hand JIT and disabled library validation to the main
# app too, so instead each sidecar gets only what it needs:
#
#   deno            allow-jit, allow-unsigned-executable-memory  (entitlements/deno.plist)
#   yt-dlp          disable-library-validation,                  (entitlements/yt-dlp.plist)
#                   allow-unsigned-executable-memory (libffi/ctypes on Intel)
#   ffmpeg/ffprobe  none (static builds)
#   main app        none
#
# All keep the hardened runtime. The app bundle is re-signed last (inside-out)
# without --deep, so the sidecar signatures made here are kept.
set -euo pipefail

app="${1:?usage: macos-sign-sidecars.sh <ClipCutter.app> [identity]}"
identity="${2:--}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ents="$here/entitlements"
macos="$app/Contents/MacOS"
main="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$app/Contents/Info.plist")"

sign() {
  codesign --force --sign "$identity" --options runtime --timestamp=none "$@"
}

for b in deno yt-dlp ffmpeg ffprobe "$main"; do
  test -f "$macos/$b" || { echo "missing $macos/$b" >&2; exit 1; }
done

sign --entitlements "$ents/deno.plist" "$macos/deno"
sign --entitlements "$ents/yt-dlp.plist" "$macos/yt-dlp"
sign "$macos/ffmpeg"
sign "$macos/ffprobe"
# Seals the bundle and signs the main executable (no entitlements).
sign "$app"

codesign --verify --deep --strict --verbose=2 "$app"

# Check what each binary ended up with.
entitlement_keys() {
  # `|| true`: a binary with no entitlements makes grep match nothing (exit 1),
  # which pipefail + set -e would turn into a silent script exit.
  { codesign -d --entitlements - --xml "$1" 2>/dev/null |
    grep -o '<key>[^<]*</key>' || true; } | sed 's/<[^>]*>//g' | sort | tr '\n' ' ' | sed 's/ $//'
}
expect() {
  local bin="$1" want="$2" got flags
  got="$(entitlement_keys "$macos/$bin")"
  flags="$(codesign -dv "$macos/$bin" 2>&1 | sed -n 's/.*flags=\(0x[0-9a-f]*\)(\([^)]*\)).*/\2/p')"
  echo "$bin: flags=($flags) entitlements=[$got]"
  case ",$flags," in *,runtime,*) ;; *) echo "error: $bin is not signed with the hardened runtime" >&2; exit 1 ;; esac
  if [ "$got" != "$want" ]; then
    echo "error: $bin has entitlements [$got], expected [$want]" >&2
    exit 1
  fi
}
expect deno "com.apple.security.cs.allow-jit com.apple.security.cs.allow-unsigned-executable-memory"
expect yt-dlp "com.apple.security.cs.allow-unsigned-executable-memory com.apple.security.cs.disable-library-validation"
expect ffmpeg ""
expect ffprobe ""
expect "$main" ""
