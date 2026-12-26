# ClipCutter design

ClipCutter is a desktop app (macOS and Windows; Linux builds in CI) that downloads one video from a YouTube link, cuts it into time ranges the user types, and writes either one file per range or one joined video. Optional cross dissolves: fade in from black at the start, fade out to black at the end, and dissolves between cuts.

## Architecture

```
app/ (Tauri 2)
  src/            TypeScript UI, no framework, built with Vite
  src-tauri/      Rust: Tauri commands, job runner thread, events to the UI
crates/cc-core      Time ranges, edit plan validation, ffmpeg/ffprobe argument building and running
crates/cc-download  URL validation, yt-dlp argument building and running, yt-dlp update
crates/cc-job       The job runner (request checks, one-job slot, pipeline order, events); no Tauri dependency
crates/cc-cli       Headless `cc-cli` that runs the same cc-job pipeline, for end-to-end tests
binaries (sidecars) deno (JavaScript runtime yt-dlp needs for YouTube), ffmpeg, ffprobe: fetched in CI with pinned SHA-256 and bundled via Tauri externalBin
yt-dlp              the unpacked ("onedir") build, a folder bundled as a Tauri resource (see Sidecars and yt-dlp updates)
```

Pipeline for one job:

1. `cc_download::validate_url` accepts only a single YouTube video URL (see Rules).
2. `cc_download::fetch_info` runs `yt-dlp --dump-single-json` (with `--ffmpeg-location`, like the download) and returns title, id and duration plus yt-dlp's whole JSON. The UI starts this by itself as soon as the link field holds something that looks like one YouTube video (on paste or Enter at once, otherwise 600 ms after typing stops; a link typed without `https://` gets it added); there is no Load button. One lookup runs at a time; a result for a link that has since changed is ignored, and the same video id is not looked up twice in a row. Nothing downloads until the user presses "Download & cut".
   The JSON is kept in `cc_download::InfoCache`: one private folder `clipcutter-info-<random>` (0700) in the temp folder, one `<id>.json` (0600, at most 8 MB) per video, used for at most 30 minutes (stream links in it expire after a few hours). Fetch times live in memory only; the folder is removed at app exit and by the startup sweep (after 30 minutes).
   **One YouTube look-up per video:** when a job starts and the automatic lookup left a fresh JSON for that id, the job skips its info step and logs "Using the video info from when you loaded it (N s ago)"; otherwise it looks the video up itself and keeps that JSON. The JSON a job takes this way (`InfoCache::get_for_job`) is held in memory for that job's download (`take_for_job`), so a look-up taken at 29:59 is not lost to the 30-minute limit before the download starts.
3. The user enters ranges, as text or on the video (see "Section 2: Text and Pick on video"); the UI validates them live with `cc_core::parse_ranges` (via a Tauri command).
4. `cc_download::download` downloads the full video into a private temp work folder as `<id>.mp4`. With a kept JSON it copies it into the work folder (`.info.json`, 0600) and runs `yt-dlp --load-info-json <absolute path>` instead of `-- <URL>`, so yt-dlp does not extract the page again; `-f` still selects the formats from the JSON's format list, and every other safety flag stays. If that run fails with an expired/refused stream link (HTTP 403/404/410, "unable to download video data", "Requested format is not available"), it falls back once to a normal URL download and logs why.
   With "Download only the selected parts" on (`sectionsOnly`), `cc_download::download_sections` downloads just each range plus 5 s around it instead (see Downloading only the selected parts).
5. `cc_core::probe` reads duration, audio presence, size and frame rate with ffprobe.
6. `cc_core::validate_plan` and `cc_core::build_jobs` produce one or more ffmpeg jobs.
7. `cc_core::run_ffmpeg` runs each job, reporting progress from `-progress pipe:1`.
8. Outputs go to the chosen output folder. The temp folder is deleted afterwards (also on error and cancel).

## Rules every module follows

- **No shell, ever.** Processes are started with `std::process::Command` and an argument vector. User text never becomes an option: the URL is passed after `--`. The one exception to `--` + URL is `--load-info-json <file>`, whose value is an absolute path the app created in its private work folder, placed right after the flag.
- **yt-dlp is always run with** `--no-config --ignore-config --no-playlist --no-exec`-equivalent behaviour (never pass `--exec`), `--restrict-filenames`, `--ffmpeg-location <bundled ffmpeg>`, and an output template made only from the video id inside the work folder. No cookies, no browser access.
- **URL allowlist:** scheme `https` (also accept `http`, upgraded to `https`); host exactly `youtube.com`, `www.youtube.com`, `m.youtube.com`, `music.youtube.com`, `youtu.be`. Paths `/watch?v=ID`, `/shorts/ID`, `/live/ID`, `/embed/ID`, `youtu.be/ID`. ID is 11 chars of `[A-Za-z0-9_-]`. The app rebuilds a canonical URL `https://www.youtube.com/watch?v=ID` and passes only that to yt-dlp (drops `list=`, `t=`, everything else).
- **Output files** never overwrite an existing file: add ` (2)`, ` (3)`, ... Filenames come from the title, sanitized: strip control, bidi and path characters (`/ \ : * ? " < > |`), trim dots and spaces, avoid Windows reserved names (`CON`, `NUL`, `COM1`...), cap at 80 chars, fallback to the video id.
- **Cancel** kills the child process (and waits for it), then cleans the work folder.
- **Children die with the app** where the OS allows (`cc_core::child`): Linux `PR_SET_PDEATHSIG`; Windows a kill-on-close job object, with every child started `CREATE_SUSPENDED`, assigned to the job and only then resumed (its initial thread is found with a Toolhelp32 thread snapshot; if it cannot be resumed the child is killed and the spawn fails). macOS: see Known limitations.
- **Limits:** at most 50 ranges; each range at least 0.1 s; end must not exceed the media duration (a range ending past the end is an error, not silently clamped); dissolve duration 0.1 to 5.0 s.
- **Logs** never include full command lines with user paths in release builds beyond what is needed; never cookies or tokens (there are none).

## Time ranges

Input text, one range per line (also accept commas or semicolons between ranges). Blank lines ignored.

- Timecode forms: `S`, `M:S`, `H:M:S`, each with up to 3 decimals (`.5`, `10.` and `0:10.` are accepted). The first field can be any size; later fields are 1–2 digits and below 60 (`1:2:3` = 1:02:03).
- A range is `start - end` (separators `-`, `–`, `—`, `−` (U+2212), U+2010–2012, U+FE58, U+FE63, U+FF0D or `to`; spaces optional). `end` may be `end` (meaning media duration). An end up to 0.5 s past the real duration is clamped to it (YouTube rounds durations); anything further is an error.
- Ranges are kept in the order typed (not sorted); overlaps are allowed (they are just separate clips).
- Precision: milliseconds.

## Section 2: Text and Pick on video

Section 2 has two tabs (ARIA tabs; Left/Right/Home/End move between them). Both edit the same ranges, and **the text is the source of truth**:

- **Text**: the textarea, unchanged.
- **Pick on video**: each time the tab is opened it reads the clips from the last `check_ranges` result for the current text. Empty text = no clips. While the text is being checked it says "Checking the ranges…"; if the text has an error it shows "Fix the text ranges first." with a "Go to Text" button and changes nothing. Every change made in the picker writes canonical text back (one `start - end` per line, times as `M:SS.d` / `H:MM:SS.d` with up to 3 decimals, `end` for an end at the video length; e.g. `0:10.0 - 0:25.5`) and checks it again; the checker's message shows under both tabs. The picker never writes while it is hidden, blocked or a job runs. It needs the video length from the info look-up; without one it says so and points to the Text tab.
- The picker: a small `<video>` playing the preview, a timeline (one bar per clip, overlapping clips on separate rows, a playhead; click or drag on empty space to seek; drag a bar's ends to change start/end, its middle to move it; drags keep each clip at least 0.1 s long and inside the video, other mistakes are left to the checker), Play, "Set start" / "Set end" at the playhead for the selected clip (with no clips they make one), "Add clip" (5 s from the playhead), and a list of clips with start/end boxes (same time forms as the text, `end` allowed in the end box; a bad time is refused in place) and a Delete button each. Keys while focus is in the picker but not in a box: Space play/pause, Left/Right 1 s, Shift+Left/Right or `,` `.` one frame (1/30 s), I set start, O set end.

### Preview copy

- Downloaded only when the Pick tab is open **and** the video info has loaded (whichever comes last); never if the tab is never opened. The UI calls `preview_video` with the link; Rust reuses the saved info JSON with `--load-info-json` when it is fresh (no new YouTube look-up), else passes the canonical URL after `--`.
- yt-dlp runs with every flag from Rules plus `-f 18/worst[ext=mp4][vcodec!^=av01]/worst[ext=mp4]/worst` (one file with video and audio, about 360p), `--max-filesize 300000000`, `--match-filters "!is_live & duration <=? 10800"` (no preview of a live stream, even when the info is not saved), `--remux-video mp4`, `--ffmpeg-location`, `--paths <preview folder>`, `--output %(id)s.%(ext)s`. A video longer than 3 h (known from the info) is refused before yt-dlp runs; a size yt-dlp reports above 300 MB stops the run (process tree killed); a finished file above it is deleted; yt-dlp's own "larger than max-filesize" / "does not pass filter" skips give the same messages: "No preview: … You can still use the timeline." The timeline then works without video.
- **Folder:** `cc_download::PreviewStore`: one private folder `clipcutter-preview-<random>` (0700) in the temp folder, at most one preview (`<id>.mp4`) in it; emptied before each download, deleted when the link changes to another video (`discard_preview`), 15 minutes after the user leaves the Pick tab (UI timer), at app exit, and by the startup sweep (same rule as the info folder: after 30 minutes).
- **One yt-dlp at a time; a job comes first.** `preview_video` is refused while a job, a yt-dlp update or a look-up runs (it holds the update lock while it checks and reserves its slot, as `start_job` does). `start_job` stops a running preview at once and the job thread waits (up to 10 s) until its yt-dlp has exited; `update_ytdlp` and `video_info` stop it and wait too. The UI then shows "The preview loads after Download & cut is done." and asks again when the job (or update) is over. Progress: `preview-progress` events (`{ videoId, percent, message }`) and the usual elapsed / last-line status; every step goes to the activity log (job id `null`).
- **Playing it (security):** the webview plays the file through Tauri's asset protocol (`convertFileSrc`). `tauri.conf.json` enables the protocol with an **empty** static scope (`"assetProtocol": { "enable": true, "scope": [] }`, Cargo feature `protocol-asset`); after a download Rust checks the path with `PreviewStore::served` (the exact file it recorded: a regular file, not a link, named `<id>.mp4` directly in its private folder, canonicalized) and only then adds that one file with `asset_protocol_scope().allow_file`. The CSP changes only `media-src`, from `'none'` to `asset: http://asset.localhost` (macOS/Linux and Windows forms of the asset URL); no remote media, no YouTube embed, `img-src`/`connect-src`/`default-src` unchanged. Note from Tauri's docs: on Linux, WebKitGTK loads `<video>` asset URLs through a GStreamer plugin that reads files directly, so there the scope does not limit media playback; the webview only ever sets `src` to the path Rust returned, and the CSP still blocks any script but the app's own.

## Output modes and transitions

- **Separate clips:** one file per range, `<title> - clip 01.mp4`. `fade_in` / `fade_out` apply to each clip's start and end. `between` does not apply.
- **Joined:** one file `<title> - edit.mp4` with ranges in order. `between` puts a cross dissolve (`xfade=transition=fade` + `acrossfade`) of `duration` between neighbours; each dissolve shortens the total by `duration`. `fade_in` fades from black (video `fade=t=in`, audio `afade=t=in`) at the start; `fade_out` fades to black at the end.
- **No ranges:** the whole video is saved as `<title>.mp4` (remuxed, no re-encode, unless fades are on).
- Dissolve duration must be shorter than half of the shortest clip that receives a dissolve or fade on both ends; otherwise `validate_plan` returns an error that names the clip.
- Encoding: H.264 `libx264 -preset veryfast -crf 18 -pix_fmt yuv420p`, AAC 192 kb/s, `-movflags +faststart`. Cuts are frame-accurate (re-encode). Video without audio: audio filters are skipped.
- Every clip is padded and then trimmed to its exact length on both streams (cloned last frame / silence), so clips stay in sync when the audio and video tracks of the source end at different times.
- Joined pipeline (bounded memory, at most two inputs per ffmpeg run): (1) each clip is cut and split into head, body and tail pieces (near-lossless H.264 + PCM in a private temp folder); (2) each dissolve is rendered from tail i and head i+1 (`xfade` + a sample-exact audio crossfade); (3) the concat demuxer (`-safe 1`, generated names only) plays body 1, dissolve 1, body 2, ... and one final encode applies the timeline fades. Cuts are counted in frames and audio samples. Peak memory is about 0.5 GB regardless of the number of ranges; temp disk is roughly proportional to the selected length.

## Downloading only the selected parts

A checkbox in Output, "Download only the selected parts (faster for long videos)", off by default and shown only when there are ranges and the video's length is known. The UI sends `sectionsOnly` only with ranges.

**Plan** (`cc_core::sections::plan_sections`): each range is padded by 5 s on both sides, clamped to 0 and to yt-dlp's duration, sorted, and ranges that overlap or touch are merged into one section. A section that reaches the duration is downloaded to the end (`*START-inf`). If the sections add up to 80 % of the video or more, or the length is unknown, or the ranges do not parse against yt-dlp's length, the whole video is downloaded as before; the log says which.

**Download** (`cc_download::download_sections`): one yt-dlp run with one `--download-sections "*START-END"` per section (numbers in seconds with up to 3 decimals, built from the plan only), output template `%(id)s.%(section_start)s.%(ext)s` in the work folder, and `--downloader-args "ffmpeg_o:-copyts -progress pipe:2 -stats_period 1 -loglevel error"` (constant text). yt-dlp then runs its ffmpeg downloader once per section, in order: `ffmpeg -ss START -t LEN -i <video URL> -ss START -t LEN -i <audio URL> -c copy -map 0:0 -map 1:0 -f mp4`. There is no separate merge step and no remux for an mp4 target. Each part is reported by `--print after_move:CCPART %(section_start)s %(filepath)s`, matched to its section (within 1.5 ms) and checked to be inside the work folder; a missing part is an error. It keeps the info-JSON path (`--load-info-json`) and its stale-link fallback. `--force-keyframes-at-cuts` is not used: it would re-encode every part.

**Exact offsets (measured, Dec 2026, yt-dlp nightly + ffmpeg 7.1, YouTube DASH formats).** With `-c copy` and input `-ss`, the video in each part starts at the keyframe before START (a pre-roll of 0.8–5 s in the tests); the audio starts at START (to the AAC frame).
- Without `-copyts` the mp4 muxer shifts the part so that time 0 is the first video frame at or after START, not START itself: matching packets (by size) against a full download of the same formats gave offsets of START + 0 (65, 300.5 on a 30 fps video whose frames fall there), +16.7 ms (620.25), +15.9 ms (1000.25) and +24.8 ms (3595, 29.97 fps), i.e. up to one frame, with the audio unshifted. A clip cut at START + x would be up to a frame late, and audio and video out of step by as much. (A real 2-minute clip cut this way matched the clip from the whole download only at a shift of one frame.)
- With `-copyts` each part keeps the video's own timestamps: ffprobe's format `start_time` (`MediaInfo::start`) is where the part starts on the video's timeline (e.g. 3589.986 for `*3595-3606`, 4999.294 for `*5000.123-5008`, 996.462 for `*1000.25-1006`). Using it as the offset, frames decoded from the part at video time t were bit-identical to the full download's frames at t (mean squared error 0.00 at shift 0; 3.8–8.0 at ±1 frame) at 3596, 5001 and 1000.5, and the audio cross-correlation lag was 0.04, 0.35 and 0.98 ms (about 2–47 samples at 48 kHz; ffprobe rounds start times to the millisecond). So the offset is exact by construction, not estimated.
- Tools: `align.py` (frame MSE at shifts −4…+4 frames and audio cross-correlation) and `match.py` (packet-size matching), run on 144p downloads (format 160 + 140) of Big Buck Bunny and of a 1:45:55 video.

**Cutting** (`cc_job::parts::prepare`, `cc_core::build_jobs_from_sources`): each part is probed; parts must share size, frame rate, aspect, range and audio, and start between 60 s before and 0.1 s after their section (otherwise the timestamps were not kept and the whole video is downloaded instead). Each clip is cut from the part that holds it, with its times moved by the part's `start`; ffmpeg's input `-ss` counts from the file's start time and the cut re-encodes, so it is frame-accurate from the pre-roll keyframe. Separate clips, joined clips and dissolves across parts use the same jobs as a whole download, one input per clip. The plan keeps the video's own times, so messages name the times the user typed. `end` means the real end of the last part when it runs to the end of the video. A clip that ends after its part (a short part) makes the job fall back.

**Progress:** ffmpeg's `out_time_us` / `total_size` lines (not logged) give each part's share, weighted by part length; the message is "Downloading part i of n: …" with size, speed and time left. They also keep the 600 s idle timeout from firing during a quiet part.

**Fallback:** if the part download fails for any reason other than cancel, an unavailable video, a bot check or a full disk, or the parts cannot be used, the job logs "Downloading only the selected parts did not work (…). Downloading the whole video instead." and downloads the whole video once. A part download refused with HTTP 403 (ffmpeg's "Server returned 403 Forbidden"; seen right after a fresh look-up) is first tried once more after 5 s.

**Speed:** ffmpeg reads each stream with one long HTTP request, which YouTube serves at about 260 KB/s (about 2x real time at 720p), while yt-dlp's own downloader fetches 10 MB chunks at full speed. Measured here: 2 minutes (2:10 with padding) of a 1:45:55 720p video took 68 s to download as a part, the whole video 48.6 s on this fast link (about 800 MB). The parts win on connections slower than about the whole video's size divided by the part's download time (here about 100 Mbit/s) and always win on disk space; HLS formats were faster (25 s of 1080p in 6.4 s) but one HLS part lacked its first 3.2 s of audio, so they are not used.

## Shared types (contract between modules)

`cc-core` (crates/cc-core/src/lib.rs) and `cc-download` (crates/cc-download/src/lib.rs) contain the public signatures. Change a signature only together with its callers, and say so in your report.

## Events from Rust to the UI

Tauri event `job-progress`, payload:

```json
{ "jobId": 1, "stage": "info|download|probe|process|done|error|cancelled",
  "percent": 0.0, "clip": 1, "clipCount": 3, "message": "text", "outputs": ["/path/file.mp4"] }
```

### Activity log (what is happening right now)

Tauri event `activity`, sent for every step and for the tools' own output lines, payload:

```json
{ "jobId": 1, "at": 1734600000000, "level": "info|warn|error|debug",
  "source": "app|yt-dlp|ffmpeg|ffprobe|deno", "text": "one line" }
```

- `jobId` is `null` for work outside a job (`video_info`, `preview_video`, `update_ytdlp`, `check_ytdlp_update`, startup checks).
- `at` is milliseconds since 1970 (UTC).
- Text is cleaned before it is sent: ANSI codes stripped, at most 500 characters, the home folder shown as `~`, no URLs other than the canonical `https://www.youtube.com/watch?v=ID`, no cookie or authorization values, yt-dlp's `[debug] Proxy map: {...}` (system proxies and the no-proxy host list) shown as `[hidden]`, and absolute paths outside the home folder shown as `<path>` unless they are inside one of the app's own folders (executable, resources, app data, logs, temp; set once at startup with `cc_core::activity::set_app_folders`; Windows-style paths compared in any letter case). The same cleaning applies to the diagnostics report.
- At most 20 events per second per run. Progress lines that repeat (yt-dlp `[download]` percentages, ffmpeg `frame=`/`time=` lines) are collapsed so at most one goes out every 2 s.
- yt-dlp's info lookup runs with `-v` so its steps (`[youtube] ...: Downloading webpage`, `[jsc:deno] Solving JS challenges`) reach the log; `[debug]` lines go out as level `debug`.
- Every event is also appended to the log file `<app log dir>/clipcutter.log` (macOS `~/Library/Logs/com.hurstsolutions.clipcutter/`, Windows `%LOCALAPPDATA%\com.hurstsolutions.clipcutter\logs\`). The file is capped at 2 MB and rotated once to `clipcutter.log.1`. Each line: `<ISO time> <level> <source> [job N] text`.

`job-progress` also carries, during the download stage, optional `downloadedBytes`, `totalBytes`, `speedBps` and `etaSecs` (any may be missing), and `message` names the current step in plain words ("Downloading video (1 of 2): 45 MB of 120 MB, 3.1 MB/s, about 25 s left", "Downloading part 1 of 2: 14 MB, 262 KB/s, about 6 s left", "Cutting clip 2 of 3", "Making the dissolve between clips 1 and 2", "Joining the clips").

Errors and timeouts never drop the tool output: a timeout's error text says which step timed out and after how long, and the last 40 lines of the tool's stderr go into `details` (job errors) and into the activity log (all errors). The info lookup times out after 180 s, not 60 s, because the first run on a Mac can be slow (macOS checks the newly unpacked yt-dlp files).

## Tauri commands

| Command | Args | Returns |
| --- | --- | --- |
| `video_info` | `url: String` | `{ id, title, durationSecs, thumbnail }` |
| `check_ranges` | `text: String, durationSecs: f64` | `{ ok, ranges: [{start,end}], error }` |
| `start_job` | `request: JobRequest` | `jobId: u64` (one job at a time; second start is refused) |
| `cancel_job` | `jobId: u64` | `()` |
| `default_output_dir` | | `String` |
| `pick_output_dir` | | `Option<String>` (dialog plugin) |
| `reveal_output` | `path: String` | `()` (only paths this app wrote) |
| `tool_versions` | | `{ ytDlp, ytDlpProblem, ytDlpUpdated, ffmpeg }`: `ytDlpProblem` says why `ytDlp` is null (`notResponding`: timed out, `notWorking`: ran and failed, null: not found); the footer shows "yt-dlp not responding" / "not working" / "not found". `ytDlpUpdated`: the app runs a folder from "Update yt-dlp". |
| `check_ytdlp_update` | | `{ current, latest, updateAvailable, checkedAt, error }` (below) |
| `update_ytdlp` | | `String` new version; refused when a fresh check says the copy is the latest |
| `use_bundled_ytdlp` | | `String` version: go back from an updated yt-dlp to the bundled one (footer link "Use the bundled yt-dlp", shown only while `ytDlpUpdated`); refused while a job or an update runs |
| `preview_video` | `url: String` | `{ videoId, path, bytes }`: the preview for "Pick on video" (below "Preview copy"); refused while a job, update or look-up runs, or when too long/large |
| `discard_preview` | | `()`: stops a preview download and deletes the preview |
| `read_log` | | `String`: the last 200 KB of the log file (both files if rotated) |
| `open_log_folder` | | `()` opens the log folder in Finder / Explorer |
| `diagnostics` | | `String`: plain-text report to paste into a bug report (below) |

`diagnostics` does not take the update lock (a hanging tool used to keep Start and Update saying an update was running for up to 60 s): running the active copy needs none, since a version folder never changes once the record names it and a folder a yt-dlp of this process runs from is never deleted. Report: app version, OS name and version, CPU architecture (and whether the app runs translated under Rosetta), the path (home as `~`) and version of each bundled tool, the time each tool took to answer `--version` (the active yt-dlp and the bundled one), the active yt-dlp version folder with its version, where it came from (the app bundle or an update) and whether it has run since it was installed, the previous folder if one is kept, the version folders present, whether the folder is writable, whether the active launcher matches the bundled one, the latest yt-dlp release the app knows of and when it was checked, the quarantine attribute on macOS (`xattr -p com.apple.quarantine`), and the last 100 log lines. No URLs except canonical video URLs, no personal file names except under `~`.

`JobRequest`: `{ url, rangesText, mode: "separate"|"joined", fadeIn, fadeOut, between, dissolveSecs, outputDir, sectionsOnly }` (`sectionsOnly` may be missing: false). `cc-cli` takes it as `--sections-only`.

## Sidecars and yt-dlp updates

- Bundled: `ffmpeg`, `ffprobe`, `deno` per target, as Tauri `externalBin` named `binaries/<name>-<target-triple>`; on Linux `binaries/clipcutter-<name>-<target-triple>` (`app/src-tauri/tauri.linux.conf.json`), because the .deb installs externalBin files into `/usr/bin`, where `ffmpeg`/`ffprobe` belong to the distribution's package. `cc_job::paths::sidecar_path` prefers `clipcutter-<name>` on Linux; yt-dlp, given `--ffmpeg-location /usr/bin/clipcutter-ffmpeg`, finds `clipcutter-ffprobe` itself (it swaps the tool name inside the file name). The release job installs the built .deb on the runner and checks the files land in `/usr/bin/clipcutter-*` and `/usr/lib/ClipCutter/yt-dlp-onedir/` and that no `/usr/bin/ffmpeg`, `ffprobe` or `deno` is ours. yt-dlp is the unpacked ("onedir") PyInstaller build of the pinned release (`yt-dlp_macos.zip`, universal2; `yt-dlp_win.zip`; `yt-dlp_linux.zip`): `scripts/fetch-sidecars.mjs` unzips it into `app/src-tauri/resources/yt-dlp-onedir/` (the launcher `yt-dlp_macos` / `yt-dlp.exe` / `yt-dlp_linux`, `_internal/`, and `clipcutter-bundle.json` with the version and the zip's SHA-256), and `tauri.conf.json` bundles that folder as the resource `yt-dlp-onedir/` (macOS `Contents/Resources/`, Windows the install folder, Linux `/usr/lib/ClipCutter/`, dev builds next to the executable). `Sidecars::locate(exe_dir, resource_dir, data_dir)` finds it in Tauri's `resource_dir`, else next to the executable.
- Why onedir: the one-file builds unpack about 100 files into a new temp folder on every run, which macOS (and Windows Defender) scan each time: 15–28 s per run on an Intel Mac. The unpacked build is scanned once (15 s on its first run there, 0.5 s after that). Linux uses the onedir build too, so all platforms share one layout and one updater.
- Unzipping (fetch-sidecars.mjs and `cc_download::unzip`, same rules): stored/deflated entries only, no encryption, no zip64; names must be relative with `/`, without `..`, `.`, empty parts, backslashes, colons or control characters; no two names that differ only in case; at most 200 MB per file, 600 MB in all, 10 000 entries; CRC-32 checked; symlinks only with a relative target without `..`, created last, and nothing below one; the launcher and `_internal/` must be present.
- macOS signing (`scripts/macos-sign-sidecars.sh`): Tauri does not sign resources, so every Mach-O file in the folder is signed inside-out with the hardened runtime: the libraries in `_internal` (`Python`, `Python.framework/.../Python`, every `.so` / `.dylib`) without entitlements, then the launcher with `scripts/entitlements/yt-dlp.plist` (`disable-library-validation` + `allow-unsigned-executable-memory`), then the app is re-sealed. The script checks each signature; the release job checks every Mach-O file has both slices (`lipo`) and `macos-smoke.sh` runs the launcher from inside the `.app` (twice, timed, both slices).
- **The updatable copy is a folder.** YouTube changes often, so yt-dlp must be updatable without a new app release. Windows and Linux (`RunFrom::Copy`): the app runs `<app data>/yt-dlp/<version>/<launcher>`, never the bundled folder (unless preparing a version folder fails, which is logged and makes the copy not updatable). **macOS** (`RunFrom::BundleUnlessUpdated`): the bundled launcher is signed by us with library validation off, so it must not run from a folder the user (or other software running as the user) can write to: the app runs the signed bundle itself and copies nothing until the user installs an update; then it runs that version folder (yt-dlp's own ad-hoc-signed build, without our signature or entitlements). A copy of the bundle left by an earlier build is deleted at the next start.
  - **Updated folders are checked before every run** (all platforms): at install time the SHA-256 of every file (symlinks as their target) goes into the record (`active.files`); `process::run` hashes the folder again before it starts a program in it (about 0.1 s) and refuses with "could not start yt-dlp: its files changed since it was installed (<file> was added/changed/removed)", which makes the app locate the tools again: the startup logic then falls back (macOS: to the bundle; Windows/Linux: to the previous folder or a fresh copy of the bundle). A folder updated by a build that did not record hashes gets them recorded at its next start.
  - **A copy that cannot run** (Windows/Linux, e.g. AppLocker blocks programs in the app data folder): when not even a fresh copy of the bundle runs, `<app data>/yt-dlp/copy-failed.json` remembers the bundled build's id; later starts with the same build use the bundled folder at once instead of copying it again. An app update (another bundled build) or "Use the bundled yt-dlp" retries.
  - **"Use the bundled yt-dlp"** (`cc_download::use_bundled_ytdlp`): Windows/Linux copy the bundle into a new version folder, check it runs and make it active; macOS removes the record and runs the bundle. Old folders go unless a yt-dlp of this process runs from them. `<app data>/yt-dlp/active.json` records the active folder, its version, where it came from (`"origin": "bundle"` with the bundled zip's SHA-256, or `"update"`), the previous folder, and whether the active one has run since the switch (`confirmed`). It is replaced atomically (temp file, then rename); `<app data>/yt-dlp/.lock` is held while folders or the record change.
  - At startup (`ensure_updatable_copy`): with no record, a missing folder, a folder from another bundled build (an app update), or an updated folder older than the bundled build, the bundled folder is copied (via a `.tmp-*` folder, then renamed) into a new version folder and the record switched to it, keeping the old one as `previous`. Copying means macOS scans it once and keeps that. Then the active launcher answers `--version` (60 s allowed: the first run is the slow one); if it fails, the previous folder is used if it runs, else a fresh copy of the bundle. After a successful run the record is confirmed and every other folder is deleted, except one a yt-dlp of this process runs from; a folder Windows still has locked is left for the next start. The single-file copy of earlier builds (`<app data>/bin/yt-dlp[.exe]`, `.copied-from`, `.bundled-yt-dlp-version`) is deleted at the first start without being run.
  - **"Update yt-dlp"** (`cc_download::update_ytdlp(ytdlp, data_dir, ...)`, which also accepts the bundled launcher on macOS when there is no record; the onedir builds refuse `yt-dlp -U`): ask GitHub for the latest tag (below); if it is not newer, nothing happens. Otherwise download `SHA2-256SUMS` and `SHA2-256SUMS.sig` from `https://github.com/yt-dlp/yt-dlp/releases/download/<tag>/` and check the OpenPGP signature against yt-dlp's signing key, compiled in (`crates/cc-download/src/ytdlp-signing-key.asc` = `public.key` of the yt-dlp repository at tag 2026.12.12; fingerprint `AC0CBBE6848D6A873464AF4E57CF65933B5A7581`, pinned and checked); then download this platform's zip (at most 200 MB, 15 minutes) while hashing it, and compare with the SUMS line for exactly that file name. Redirects are followed only to `objects.githubusercontent.com` and `release-assets.githubusercontent.com` (https, at most 3). The zip is unpacked with the rules above into a temp folder, moved to `<app data>/yt-dlp/<version>/`, and its launcher must print that version within 60 s (downloaded files carry no quarantine; the zip's binaries are ad-hoc signed by yt-dlp). Only then is the record switched; the previous folder stays until the new one has run at the next start. Any failure leaves the old version active and is reported ("yt-dlp was not updated: ..."); every step is logged. The app then runs the new launcher and refreshes the update check without asking GitHub again.
  - The signature check (`cc_download::openpgp`) supports exactly what yt-dlp's releases use: one v4 binary-document signature packet, RSA (2048–8192 bits) over SHA-256 or SHA-512, issued by the pinned key (issuer fingerprint or key ID must match), no unknown critical subpackets. The packets are parsed in ClipCutter; the RSA PKCS#1 v1.5 verification is ring's (already used for TLS). No general OpenPGP crate is used: the maintained pure-Rust one (rpgp, `pgp`) adds about 140 crates, including `rsa`, which `cargo audit` flags (RUSTSEC-2023-0071).
- Windows: yt-dlp and its children still run in the job object. A version folder is never changed once the record names it, and old folders are deleted only at a later start, so a running yt-dlp.exe never loses its files.
- **Is a newer yt-dlp out?** yt-dlp has no "check only" mode, so `cc_download::latest_ytdlp_version` asks GitHub: `GET https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest` (that one URL, https only, no redirects, 10 s total, at most 1 MB, `User-Agent: ClipCutter/<version>`, the system's trust store). Only `tag_name` is read, and only if it looks like a yt-dlp version. `check_ytdlp_update` returns `{ current, latest, updateAvailable, checkedAt (ms since 1970), error }`; `updateAvailable` is true only when both versions are known, `latest` is newer and the app runs a version folder (otherwise `error` says why). The answer is cached for 6 hours (30 minutes after a failure) and only for the same copy version; a successful update refreshes it without asking GitHub again. Each real check is logged ("Checking for a newer yt-dlp", then "yt-dlp X is the latest" / "yt-dlp Y is available (you have X)" / "Could not check for a yt-dlp update: ...").
- The UI checks at startup (after `tool_versions`) and every 6 hours (30 minutes after a failure), never while a job or update runs (it checks right after instead). The "Update yt-dlp to <latest>" button is shown only when `updateAvailable`; the footer adds "· up to date" after a successful check with nothing newer, and nothing when the check failed (the reason is only in the log).
- ffmpeg is GPL; it ships as a separate executable with its licence and a source link in `THIRD_PARTY_NOTICES.md`.

## Startup sweep

`cc_job::sweep_stale` runs once at startup on its own thread and removes what a crashed or killed run left: `clipcutter-<12 random>` work folders, `clipcutter-ytdlp-<12>` and `clipcutter-info-<12>` folders in the temp folder; `.ClipCutter-<12>` part folders, `.ClipCutter-<12>.part.mp4` and `.ClipCutter-write-test-<8>` files in the output folders. Only exact names (prefix, exact count of ASCII letters/digits, suffix; compared in the case the folder listing returns, so a `.clipcutter-…` look-alike is never touched), real files/folders owned by the user (never a symbolic link, never followed), unchanged for 24 h. Output folders: the default one and the last 10 a job wrote to (`<app data>/recent-output-folders.json`, newest first, absolute paths only; written when a job starts). The yt-dlp updater keeps all its temp files in `<app data>/yt-dlp/` (`.tmp-*`, `.dl-*.zip`, `.active.*.tmp`, the diagnostics' `.clipcutter-diag-*` write test); the store cleanup at every start removes them once they are an hour old.

## Known limitations

- **macOS: a force-quit can leave ffmpeg running.** macOS has no parent-death signal. ffmpeg does not stop on stdin EOF (it reads keys only and treats EOF as "no key"; checked in ffmpeg 7.1's `check_keyboard_interaction`) and ignores a broken `-progress` pipe (SIGPIPE is ignored, write errors are not fatal). The cheap alternatives all need a second process that outlives the app (a watchdog), which itself would be orphaned. An orphan finishes its current pass (no further pass starts) and the startup sweep removes its files after 24 h.
- **yt-dlp's own ffmpeg child on force-quit (Linux).** The onedir yt-dlp runs as one process (checked: no bootloader child, unlike the one-file build), and it dies with the app (`PR_SET_PDEATHSIG`). An ffmpeg that yt-dlp itself started (merging formats) is its child, not ours: on a force-quit it is orphaned and finishes the merge into the work folder (bounded, local files), which the sweep removes. Cancel kills the whole process group.
- **The updated-folder hashes are kept next to the folder** (in `active.json`, in the same user-writable app data folder): they catch corruption and a partial or careless change, not software that runs as the user and rewrites both. That software could run its own code anyway; what it cannot do any more on macOS is make our signed launcher (library validation off) load its libraries, because that launcher only runs from the app bundle. The check also leaves the usual window between hashing and starting the program.
- **Windows:** children other than through `cc_core::child::spawn` (the `ffmpeg -version` and `reg query` calls) are not started suspended; they are short and print a version.

## Folder ownership (parallel work)

| Area | Owner |
| --- | --- |
| `crates/cc-core/` | core agent |
| `crates/cc-download/` | download agent |
| `crates/cc-job/`, `crates/cc-cli/` | integration agent |
| `app/` | app agent |
| `.github/`, `scripts/`, `THIRD_PARTY_NOTICES.md` | build agent |
| `docs/`, root `Cargo.toml`, `README.md` | project manager |
