#!/usr/bin/env bash
# Pack a (re-signed) ClipCutter.app into a compressed dmg with an
# Applications link. Used instead of Tauri's dmg because the app is re-signed
# after `tauri build` (see macos-sign-sidecars.sh). macOS only.
#
#   scripts/macos-make-dmg.sh path/to/ClipCutter.app out.dmg
set -euo pipefail

app="${1:?usage: macos-make-dmg.sh <ClipCutter.app> <out.dmg>}"
out="${2:?usage: macos-make-dmg.sh <ClipCutter.app> <out.dmg>}"
name="$(basename "$app" .app)"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

# ditto keeps the code signatures intact.
ditto "$app" "$stage/$name.app"
ln -s /Applications "$stage/Applications"
mkdir -p "$(dirname "$out")"
rm -f "$out"
hdiutil create -volname "$name" -srcfolder "$stage" -fs HFS+ -format UDZO -ov "$out"
hdiutil verify "$out"
