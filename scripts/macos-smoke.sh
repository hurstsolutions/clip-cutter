#!/usr/bin/env bash
# Run every sidecar from INSIDE a built ClipCutter.app, the way the app runs
# them (hardened runtime, the entitlements from macos-sign-sidecars.sh). Fails
# if any of them does not start. macOS only.
#
#   scripts/macos-smoke.sh path/to/ClipCutter.app
#
# yt-dlp is the unpacked (onedir) build in Contents/Resources/yt-dlp-onedir/; it is
# run twice and timed (the first run is the one macOS scans).
#
# Each architecture slice the binaries contain is run: the native one directly,
# x86_64 under Rosetta when it is installed (arm64 runners), so a universal
# build is checked for both.
set -euo pipefail

app="${1:?usage: macos-smoke.sh <ClipCutter.app>}"
macos="$app/Contents/MacOS"
ytdlp="$app/Contents/Resources/yt-dlp-onedir/yt-dlp_macos"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# run_all [arch -x86_64]: the optional prefix selects the slice. (macOS ships
# bash 3.2, where "${a[@]}" of an empty array fails under set -u.)
run_all() {
  echo "== ${*:-native}"
  "$@" "$macos/ffmpeg" -hide_banner -version > "$tmp/ffmpeg.txt"
  head -n 1 "$tmp/ffmpeg.txt"
  "$@" "$macos/ffprobe" -hide_banner -version > "$tmp/ffprobe.txt"
  head -n 1 "$tmp/ffprobe.txt"
  # PyInstaller onedir: loads libpython and the extension modules from _internal/
  # (needs disable-library-validation under the hardened runtime).
  local t0 t1 t2
  t0="$(date +%s)"
  TMPDIR="$tmp" "$@" "$ytdlp" --ignore-config --version
  t1="$(date +%s)"
  TMPDIR="$tmp" "$@" "$ytdlp" --ignore-config --version > /dev/null
  t2="$(date +%s)"
  echo "yt-dlp: first run $((t1 - t0)) s, second run $((t2 - t1)) s"
  # V8 JIT (needs allow-jit under the hardened runtime).
  "$@" "$macos/deno" eval 'console.log("deno ok", Deno.version.deno, Deno.build.arch)'
}

test -f "$ytdlp" || { echo "missing $ytdlp" >&2; exit 1; }
for b in "$macos/ffmpeg" "$macos/ffprobe" "$ytdlp" "$macos/deno"; do
  echo "$(basename "$b"): $(lipo -archs "$b")"
done
run_all

host="$(uname -m)"
if [ "$host" = arm64 ]; then
  fat=1
  for b in "$macos/ffmpeg" "$macos/ffprobe" "$ytdlp" "$macos/deno"; do
    case " $(lipo -archs "$b") " in *" x86_64 "*) ;; *) fat=0 ;; esac
  done
  if [ "$fat" = 1 ]; then
    if arch -x86_64 /usr/bin/true 2>/dev/null; then
      run_all arch -x86_64
    else
      echo "::warning::Rosetta is not installed; the x86_64 slices were not run."
    fi
  fi
fi
echo "All sidecars ran from inside $app"
