#!/bin/sh
# Fake yt-dlp for cc-cli end-to-end tests. Ignores the network: "downloads" by
# copying $FAKE_SRC (a local mp4) to <--paths>/<id>.mp4 and prints the same
# --print / --progress-template lines cc-download asks the real one for.
#   FAKE_SRC=...    local video to "download" (required for downloads)
#   FAKE_TITLE=...  title to report (default: a title with characters to sanitize)
#   FAKE_DURATION=. duration to report (default 60)
#   FAKE_CALLS=...  if set, a file that gets one line per run: "info <id>",
#                   "download url <id>" or "download json <id>" (--load-info-json),
#                   with " sections N" for N --download-sections
#   FAKE_SECTIONS_FAIL=1  a run with --download-sections fails as ffmpeg would
# With --download-sections "*START-END" (END may be "inf") it does what yt-dlp does: one
# `ffmpeg -ss START -t LEN -i <src> -c copy <--downloader-args ffmpeg_o:...>` per section
# (keyframe pre-roll included), into <--paths>/<id>.<START>.mp4.
set -eu
work=""; url=""; prev=""; after_dd=0; mode=""; json=""; ffmpeg=""; nsec=0; ffargs=""
for a in "$@"; do
  if [ "$after_dd" = 1 ]; then url="$a"; fi
  case "$a" in
    --) after_dd=1 ;;
    --version) echo "2099.01.01"; exit 0 ;;
    --dump-single-json) mode=info ;;
    --no-simulate) mode=download ;;
  esac
  if [ "$prev" = "--paths" ]; then work="$a"; fi
  if [ "$prev" = "--load-info-json" ]; then json="$a"; fi
  if [ "$prev" = "--ffmpeg-location" ]; then ffmpeg="$a"; fi
  if [ "$prev" = "--downloader-args" ]; then ffargs="${a#ffmpeg_o:}"; fi
  if [ "$prev" = "--download-sections" ]; then nsec=$((nsec + 1)); fi
  prev="$a"
done
id="${url##*v=}"
from=url
if [ -n "$json" ]; then
  id=$(sed -n 's/.*"id": *"\([^"]*\)".*/\1/p' "$json" | head -n 1)
  from=json
fi
if [ -n "${FAKE_CALLS:-}" ]; then
  if [ "$mode" = info ]; then echo "info $id" >> "$FAKE_CALLS"
  elif [ "$nsec" -gt 0 ]; then echo "$mode $from $id sections $nsec" >> "$FAKE_CALLS"
  else echo "$mode $from $id" >> "$FAKE_CALLS"; fi
fi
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
    if [ "$nsec" -gt 0 ]; then
      if [ "${FAKE_SECTIONS_FAIL:-}" = 1 ]; then
        echo "CCFMT 18"
        echo "ERROR: ffmpeg exited with code 8" >&2
        exit 1
      fi
      p=""
      for a in "$@"; do
        if [ "$p" = "--download-sections" ]; then
          spec="${a#\*}"; start="${spec%%-*}"; end="${spec#*-}"
          out="$work/$id.$start.mp4"
          echo "CCFMT 18"
          if [ "$end" = inf ]; then
            # shellcheck disable=SC2086 # ffargs: words, as yt-dlp splits them
            "$ffmpeg" -nostdin -y -ss "$start" -i "$FAKE_SRC" -c copy -map 0 $ffargs \
              -f mp4 "$out.part"
          else
            len=$(awk "BEGIN { print $end - $start }")
            # shellcheck disable=SC2086
            "$ffmpeg" -nostdin -y -ss "$start" -t "$len" -i "$FAKE_SRC" -c copy -map 0 \
              $ffargs -f mp4 "$out.part"
          fi
          mv "$out.part" "$out"
          size=$(wc -c < "$out" | tr -d ' ')
          echo "CCPROG finished $size $size NA NA NA 18" >&2
          echo "CCPART $start $out"
        fi
        p="$a"
      done
      exit 0
    fi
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
