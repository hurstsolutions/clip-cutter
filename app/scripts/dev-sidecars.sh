#!/usr/bin/env bash
# Put yt-dlp, ffmpeg and ffprobe where Tauri's externalBin expects them for
# local development: app/src-tauri/binaries/<name>-<target-triple>[.exe].
# CI fetches pinned release binaries instead; binaries/ is gitignored.
#
# deno (the JavaScript runtime yt-dlp uses for YouTube) is linked from PATH if
# present. Otherwise a stub is written, because tauri-build refuses to build when
# an externalBin file is missing; the stub fails when run.
#
# Usage: app/scripts/dev-sidecars.sh [--copy]
#   Default is symlinks; --copy copies the files (needed if a tool resolves
#   its own location). If yt-dlp is not on PATH a stub that prints a version
#   and fails is written, so the app still builds and starts.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
dest="$(cd "$here/.." && pwd)/src-tauri/binaries"
mode="link"
[[ "${1:-}" == "--copy" ]] && mode="copy"

triple="$(rustc -vV | sed -n 's/^host: //p')"
if [[ -z "$triple" ]]; then
  echo "cannot determine the Rust host target triple" >&2
  exit 1
fi
ext=""
case "$triple" in *windows*) ext=".exe" ;; esac
# Linux: clipcutter-ffmpeg etc. (tauri.linux.conf.json; the .deb puts them in /usr/bin).
pre=""
case "$triple" in *linux*) pre="clipcutter-" ;; esac

mkdir -p "$dest"

place() { # name source
  local target="$dest/$pre$1-$triple$ext"
  rm -f "$target"
  if [[ "$mode" == "copy" ]]; then
    cp "$2" "$target"
  else
    ln -s "$2" "$target"
  fi
  chmod +x "$target" 2>/dev/null || true
  echo "  $1 -> $2"
}

find_tool() { command -v "$1" 2>/dev/null || true; }

echo "Sidecars for $triple in $dest:"
for tool in ffmpeg ffprobe; do
  src="$(find_tool "$tool")"
  if [[ -z "$src" ]]; then
    echo "$tool not found on PATH; install it (e.g. apt install ffmpeg / brew install ffmpeg)" >&2
    exit 1
  fi
  place "$tool" "$src"
done

src="$(find_tool yt-dlp)"
if [[ -n "$src" ]]; then
  place yt-dlp "$src"
else
  stub="$dest/yt-dlp-$triple$ext"
  rm -f "$stub"
  cat > "$stub" <<'STUB'
#!/bin/sh
# Development stub: install yt-dlp and re-run app/scripts/dev-sidecars.sh.
if [ "$1" = "--version" ]; then echo "0000.00.00-stub"; exit 0; fi
echo "ERROR: yt-dlp is not installed (development stub)" >&2
exit 1
STUB
  chmod +x "$stub"
  echo "  yt-dlp -> stub (yt-dlp not on PATH)"
fi

src="$(find_tool deno)"
if [[ -n "$src" ]]; then
  place deno "$src"
else
  stub="$dest/${pre}deno-$triple$ext"
  rm -f "$stub"
  cat > "$stub" <<'STUB'
#!/bin/sh
# Development stub: install deno and re-run app/scripts/dev-sidecars.sh.
echo "ERROR: deno is not installed (development stub)" >&2
exit 1
STUB
  chmod +x "$stub"
  echo "  deno -> stub (deno not on PATH; skipped)"
fi
