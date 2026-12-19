#!/usr/bin/env bash
# Re-sign the sidecars inside a built ClipCutter.app with per-binary
# entitlements, then re-seal the app. macOS only (needs codesign).
#
# yt-dlp is the unpacked ("onedir") PyInstaller build in
# Contents/Resources/yt-dlp-onedir/: the launcher yt-dlp_macos plus _internal/ with
# libpython (Python, Python.framework/...) and ~100 .so/.dylib files. Tauri does not
# sign resources, so every Mach-O file there is signed here, inside-out: the
# libraries first (deepest paths first), then the launcher with its entitlements.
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
#   yt-dlp launcher disable-library-validation,                  (entitlements/yt-dlp.plist)
#                   allow-unsigned-executable-memory (libffi/ctypes on Intel)
#   yt-dlp libs     none (libraries take the launcher's entitlements)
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
ytdlp_dir="$app/Contents/Resources/yt-dlp-onedir"
ytdlp="$ytdlp_dir/yt-dlp_macos"
main="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$app/Contents/Info.plist")"

sign() {
  codesign --force --sign "$identity" --options runtime --timestamp=none "$@"
}

for b in deno ffmpeg ffprobe "$main"; do
  test -f "$macos/$b" || { echo "missing $macos/$b" >&2; exit 1; }
done
test -f "$ytdlp" || { echo "missing $ytdlp" >&2; exit 1; }
test -d "$ytdlp_dir/_internal" || { echo "missing $ytdlp_dir/_internal" >&2; exit 1; }

is_macho() {
  case "$(file -b "$1")" in *Mach-O*) return 0 ;; *) return 1 ;; esac
}
# Every Mach-O file in the yt-dlp folder except the launcher, deepest paths first.
ytdlp_libs="$(mktemp)"
find "$ytdlp_dir/_internal" -type f -print | awk -F/ '{ print NF "\t" $0 }' | sort -rn | cut -f2- |
  while IFS= read -r f; do if is_macho "$f"; then printf '%s\n' "$f"; fi; done > "$ytdlp_libs"
test -s "$ytdlp_libs" || { echo "no Mach-O files found in $ytdlp_dir/_internal" >&2; exit 1; }
if find "$ytdlp_dir" -type l | grep -q .; then
  echo "error: $ytdlp_dir contains symlinks; this script only handles plain files" >&2; exit 1
fi
echo "yt-dlp: signing $(wc -l < "$ytdlp_libs" | tr -d ' ') libraries in _internal"
# codesign refuses a file inside a folder named *.framework that is not a real
# framework bundle ("bundle format is ambiguous"; the zip has
# _internal/Python.framework/Python). The signature lives inside the Mach-O
# file, so sign and check a copy in a scratch folder and put the bytes back.
scratch="$(mktemp -d)"
trap 'rm -f "$ytdlp_libs"; rm -rf "$scratch"' EXIT
sign_lib() {
  cp "$1" "$scratch/lib"
  sign "$scratch/lib" > /dev/null
  cat "$scratch/lib" > "$1"
}
while IFS= read -r f; do sign_lib "$f"; done < "$ytdlp_libs"

sign --entitlements "$ents/deno.plist" "$macos/deno"
sign --entitlements "$ents/yt-dlp.plist" "$ytdlp"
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
runtime_flags() {
  codesign -dv "$1" 2>&1 | sed -n 's/.*flags=\(0x[0-9a-f]*\)(\([^)]*\)).*/\2/p'
}
expect_path() {
  local path="$1" want="$2" got flags
  got="$(entitlement_keys "$path")"
  flags="$(runtime_flags "$path")"
  echo "${path#"$app"/}: flags=($flags) entitlements=[$got]"
  case ",$flags," in *,runtime,*) ;; *) echo "error: $path is not signed with the hardened runtime" >&2; exit 1 ;; esac
  if [ "$got" != "$want" ]; then
    echo "error: $path has entitlements [$got], expected [$want]" >&2
    exit 1
  fi
}
expect() { expect_path "$macos/$1" "$2"; }
expect deno "com.apple.security.cs.allow-jit com.apple.security.cs.allow-unsigned-executable-memory"
expect_path "$ytdlp" "com.apple.security.cs.allow-unsigned-executable-memory com.apple.security.cs.disable-library-validation"
# Every yt-dlp library: a valid signature with the hardened runtime, no entitlements.
n=0
while IFS= read -r f; do
  cp "$f" "$scratch/check"
  codesign --verify --strict "$scratch/check" || { echo "error: $f does not verify" >&2; exit 1; }
  case ",$(runtime_flags "$scratch/check")," in *,runtime,*) ;; *) echo "error: $f is not signed with the hardened runtime" >&2; exit 1 ;; esac
  test -z "$(entitlement_keys "$scratch/check")" || { echo "error: $f has entitlements" >&2; exit 1; }
  n=$((n + 1))
done < "$ytdlp_libs"
echo "yt-dlp: $n libraries signed with the hardened runtime"
expect ffmpeg ""
expect ffprobe ""
expect "$main" ""
