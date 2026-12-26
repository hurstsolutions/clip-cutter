# Fake yt-dlp for tests (POSIX sh). The test harness prepends a shebang and:
#   FAKE_MODE=...      behaviour, see the case below
#   FAKE_LOG=...       file that receives the latest argv, one argument per line
#                      (every call is also appended to "$FAKE_LOG.all", each
#                      followed by a line with one \001 character)
#   FAKE_VERSION=...   what --version prints (unless "$0.version" exists)
#   FAKE_NEW_VERSION=. what -U "updates" to
#   FAKE_OUTSIDE=...   a path outside the work folder (for escape tests)
#   FAKE_PIDFILE=...   where sleeping modes write their grandchild's pid

: > "$FAKE_LOG.tmp"
for a in "$@"; do printf '%s\n' "$a" >> "$FAKE_LOG.tmp"; done
cat "$FAKE_LOG.tmp" >> "$FAKE_LOG.all"
printf '\001\n' >> "$FAKE_LOG.all"
mv "$FAKE_LOG.tmp" "$FAKE_LOG"
# The temp folder variables yt-dlp got, and a PyInstaller-like leftover in it.
printf 'TMPDIR=%s\nTMP=%s\nTEMP=%s\n' "$TMPDIR" "$TMP" "$TEMP" > "$FAKE_LOG.env"
if [ -n "$TMPDIR" ] && [ -d "$TMPDIR" ]; then
  mkdir -p "$TMPDIR/_MEI$$" && : > "$TMPDIR/_MEI$$/libpython.so"
fi

work=""; url=""; prev=""; after_dd=0; want_version=0; want_update=0; info_json=""
for a in "$@"; do
  if [ "$after_dd" = 1 ]; then url="$a"; fi
  case "$a" in
    --) after_dd=1 ;;
    --version) want_version=1 ;;
    -U) want_update=1 ;;
  esac
  if [ "$prev" = "--paths" ]; then work="$a"; fi
  if [ "$prev" = "--load-info-json" ]; then info_json="$a"; fi
  prev="$a"
done
id="${url##*v=}"
if [ -n "$info_json" ]; then
  # What the file held and its mode while yt-dlp ran; the video id comes from it.
  cat "$info_json" > "$FAKE_LOG.json"
  if stat -c %a "$info_json" > /dev/null 2>&1; then
    stat -c %a "$info_json" > "$FAKE_LOG.json.mode"
  else
    stat -f %Lp "$info_json" > "$FAKE_LOG.json.mode"
  fi
  id=$(sed -n 's/.*"id": *"\([^"]*\)".*/\1/p' "$info_json" | head -n 1)
fi

if [ "$FAKE_MODE" = broken ]; then
  echo "ERROR: broken install" >&2
  exit 1
fi

if [ "$want_version" = 1 ]; then
  if [ -f "$0.version" ]; then cat "$0.version"; else echo "$FAKE_VERSION"; fi
  exit 0
fi

if [ "$want_update" = 1 ]; then
  echo "[debug] Fetching release info: https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest" >&2
  if [ "$FAKE_MODE" = update_fail ]; then
    echo "ERROR: Unable to obtain version info (HTTP Error 404); Please try again later" >&2
    exit 1
  fi
  if [ "$FAKE_MODE" = update_none ]; then
    echo "Latest version: stable@$FAKE_VERSION from yt-dlp/yt-dlp"
    echo "yt-dlp is up to date (stable@$FAKE_VERSION from yt-dlp/yt-dlp)"
    exit 0
  fi
  echo "Current version: stable@$FAKE_VERSION from yt-dlp/yt-dlp"
  echo "Updating to stable@$FAKE_NEW_VERSION from yt-dlp/yt-dlp ..."
  echo "$FAKE_NEW_VERSION" > "$0.version"
  echo "Updated yt-dlp to stable@$FAKE_NEW_VERSION from yt-dlp/yt-dlp"
  exit 0
fi

sleep_forever() {
  sleep 30 &
  echo $! > "$FAKE_PIDFILE"
  wait
}

case "$FAKE_MODE" in
  info_ok)
    echo "WARNING: [youtube] some harmless warning" >&2
    printf '{"id": "%s", "title": "Caf\\u00e9 \\"live\\" / test", "duration": 212.5, "thumbnail": "https://i.ytimg.com/vi/%s/maxresdefault.jpg", "_type": "video", "live_status": "not_live", "formats": []}\n' "$id" "$id"
    ;;
  info_verbose)
    echo "[debug] yt-dlp version stable@2026.01.01 from yt-dlp/yt-dlp" >&2
    printf '\033[0;33mWARNING:\033[0m [youtube] colour warning\n' >&2
    echo "[youtube] Extracting URL: https://www.youtube.com/watch?v=$id" >&2
    echo "[youtube] $id: Downloading webpage" >&2
    echo "[jsc:deno] Solving JS challenges using deno" >&2
    echo "[debug] Invoking http downloader on \"https://rr1---sn-x.googlevideo.com/videoplayback?sig=SECRET\"" >&2
    echo "[debug] Cookie: SID=SECRET" >&2
    printf '{"id": "%s", "title": "T", "duration": 5, "_type": "video"}\n' "$id"
    ;;
  info_private)
    echo "ERROR: [youtube] $id: Private video. Sign in if you've been granted access to this video" >&2
    exit 1
    ;;
  info_age)
    echo "ERROR: [youtube] $id: Sign in to confirm your age. This video may be inappropriate for some users." >&2
    exit 1
    ;;
  info_huge)
    head -c 9000000 /dev/zero | tr '\0' 'a'
    ;;
  sleep)
    sleep_forever
    ;;
  dl_stale|dl_stale_always)
    if [ -n "$info_json" ] || [ "$FAKE_MODE" = dl_stale_always ]; then
      : > "$work/$id.f137.mp4.part"
      echo "[info] $id: Downloading 1 format(s): 137+140" >&2
      echo "ERROR: unable to download video data: HTTP Error 403: Forbidden" >&2
      exit 1
    fi
    echo "fake mp4" > "$work/$id.mp4"
    echo "CCFILE $work/$id.mp4"
    ;;
  dl_ok)
    echo "CCFMT 137+140"
    : > "$work/$id.f137.mp4.part"
    echo "CCPROG downloading 0 1000 NA NA NA 137" >&2
    echo "CCPROG downloading 500 1000 NA NA NA 137 250.0 2" >&2
    echo "CCPROG downloading 1000 1000 NA NA NA 137" >&2
    echo "CCPROG finished 1000 1000 NA NA NA 137" >&2
    mv "$work/$id.f137.mp4.part" "$work/$id.f137.mp4"
    echo "CCPROG downloading 50 100 NA NA NA 140" >&2
    echo "CCPROG finished 100 100 NA NA NA 140" >&2
    : > "$work/$id.f140.m4a"
    echo "[Merger] Merging formats into \"$work/$id.mp4\"" >&2
    echo "fake mp4" > "$work/$id.mp4"
    rm -f "$work/$id.f137.mp4" "$work/$id.f140.m4a"
    echo "CCFILE $work/$id.mp4"
    ;;
  preview_ok)
    echo "[info] $id: Downloading 1 format(s): 18" >&2
    echo "CCPROG downloading 0 4000 NA NA NA 18" >&2
    echo "CCPROG downloading 2000 4000 NA NA NA 18 1000.0 2" >&2
    echo "CCPROG finished 4000 4000 NA NA NA 18" >&2
    echo "fake preview" > "$work/$id.mp4"
    echo "CCFILE $work/$id.mp4"
    ;;
  preview_grows)
    : > "$work/$id.mp4.part"
    echo "CCPROG downloading 10 NA NA NA NA 18" >&2
    echo "CCPROG downloading 999999 NA NA NA NA 18" >&2
    sleep_forever
    ;;
  preview_bigfile)
    head -c 2000 /dev/zero > "$work/$id.mp4"
    echo "CCFILE $work/$id.mp4"
    ;;
  preview_skip_size)
    echo "[download] File is larger than max-filesize (400000000 bytes > 300000000 bytes). Aborting." >&2
    ;;
  preview_skip_filter)
    echo "[download] Long video does not pass filter (duration <=? 10800), skipping .." >&2
    ;;
  preview_outside)
    echo "evil" > "$FAKE_OUTSIDE"
    echo "CCFILE $FAKE_OUTSIDE"
    ;;
  dl_sections_403_once)
    if [ ! -f "$FAKE_LOG.refused" ]; then
      : > "$FAKE_LOG.refused"
      echo "CCFMT 137+140"
      echo "[in#1 @ 0x7f] Error opening input: Server returned 403 Forbidden (access denied)" >&2
      echo "ERROR: ffmpeg exited with code 8" >&2
      exit 1
    fi
    p=""
    for a in "$@"; do
      if [ "$p" = "--download-sections" ]; then
        spec="${a#\*}"; start="${spec%%-*}"
        echo "CCFMT 137+140"
        echo "part $start" > "$work/$id.$start.mp4"
        echo "CCPART $start $work/$id.$start.mp4"
      fi
      p="$a"
    done
    ;;
  dl_sections|dl_sections_missing)
    # One file per --download-sections "*start-end", named from the start, with the
    # progress lines of the ffmpeg that yt-dlp runs for each.
    p=""
    for a in "$@"; do
      if [ "$p" = "--download-sections" ]; then
        spec="${a#\*}"; start="${spec%%-*}"
        echo "CCFMT 137+140"
        # stdout and stderr are read separately; a real part starts after a network round
        # trip, so give the reader of the CCFMT line the same head start
        sleep 0.2
        echo "out_time_us=0" >&2
        echo "total_size=1000" >&2
        echo "out_time_us=2000000" >&2
        echo "speed=4.0x" >&2
        echo "progress=end" >&2
        echo "CCPROG finished 2000 2000 NA NA NA 137+140" >&2
        echo "part $start" > "$work/$id.$start.mp4"
        if [ "$FAKE_MODE" = dl_sections ] || [ "$start" != 0 ]; then
          echo "CCPART $start $work/$id.$start.mp4"
        fi
      fi
      p="$a"
    done
    ;;
  dl_noprint)
    echo "fake mp4" > "$work/$id.mp4"
    ;;
  dl_outside)
    echo "evil" > "$FAKE_OUTSIDE"
    echo "CCFILE $FAKE_OUTSIDE"
    ;;
  dl_symlink)
    echo "evil" > "$FAKE_OUTSIDE"
    ln -s "$FAKE_OUTSIDE" "$work/$id.mp4"
    echo "CCFILE $work/$id.mp4"
    ;;
  dl_fail)
    : > "$work/$id.f137.mp4.part"
    echo "ERROR: [youtube] $id: Video unavailable. This video has been removed by the uploader" >&2
    exit 1
    ;;
  dl_sleep)
    echo "CCFMT 137+140"
    echo "partial" > "$work/$id.f137.mp4.part"
    echo "CCPROG downloading 10 1000 NA NA NA 137" >&2
    sleep_forever
    ;;
  *)
    echo "ERROR: unknown fake mode $FAKE_MODE" >&2
    exit 2
    ;;
esac
