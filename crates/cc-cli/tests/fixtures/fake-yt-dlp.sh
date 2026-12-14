#!/bin/sh
# Fake yt-dlp for cc-cli end-to-end tests. Ignores the network: "downloads" by
# copying $FAKE_SRC (a local mp4) to <--paths>/<id>.mp4 and prints the same
# --print / --progress-template lines cc-download asks the real one for.
#   FAKE_SRC=...    local video to "download" (required for downloads)
#   FAKE_TITLE=...  title to report (default: a title with characters to sanitize)
#   FAKE_DURATION=. duration to report (default 60)
set -eu
work=""; url=""; prev=""; after_dd=0; mode=""
for a in "$@"; do
  if [ "$after_dd" = 1 ]; then url="$a"; fi
  case "$a" in
    --) after_dd=1 ;;
    --version) echo "2099.01.01"; exit 0 ;;
    --dump-single-json) mode=info ;;
    --no-simulate) mode=download ;;
  esac
  if [ "$prev" = "--paths" ]; then work="$a"; fi
  prev="$a"
done
id="${url##*v=}"
title="${FAKE_TITLE:-Test: clip/cutter \"demo\"}"
case "$mode" in
  info)
    # Title is passed through printf %s, so only quotes need escaping here.
    esc=$(printf '%s' "$title" | sed 's/\\/\\\\/g; s/"/\\"/g')
    printf '{"id": "%s", "title": "%s", "duration": %s, "_type": "video", "live_status": "not_live"}\n' \
      "$id" "$esc" "${FAKE_DURATION:-60}"
    ;;
  download)
    [ -n "$work" ] && [ -f "${FAKE_SRC:-}" ] || { echo "ERROR: fake: no FAKE_SRC or --paths" >&2; exit 1; }
    size=$(wc -c < "$FAKE_SRC" | tr -d ' ')
    echo "CCFMT 18"
    echo "CCPROG downloading 0 $size NA NA NA 18" >&2
    cp "$FAKE_SRC" "$work/$id.mp4.part"
    echo "CCPROG downloading $((size / 2)) $size NA NA NA 18" >&2
    mv "$work/$id.mp4.part" "$work/$id.mp4"
    echo "CCPROG finished $size $size NA NA NA 18" >&2
    echo "CCFILE $work/$id.mp4"
    ;;
  *)
    echo "ERROR: fake yt-dlp: unsupported call: $*" >&2
    exit 2
    ;;
esac
