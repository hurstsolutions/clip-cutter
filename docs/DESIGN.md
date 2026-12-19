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
binaries (sidecars) yt-dlp, deno (JavaScript runtime yt-dlp needs for YouTube), ffmpeg, ffprobe, fetched in CI with pinned SHA-256 and bundled via Tauri externalBin
```

Pipeline for one job:

1. `cc_download::validate_url` accepts only a single YouTube video URL (see Rules).
2. `cc_download::fetch_info` runs `yt-dlp --dump-single-json` (with `--ffmpeg-location`, like the download) and returns title, id and duration plus yt-dlp's whole JSON. The UI starts this by itself as soon as the link field holds something that looks like one YouTube video (on paste or Enter at once, otherwise 600 ms after typing stops; a link typed without `https://` gets it added); there is no Load button. One lookup runs at a time; a result for a link that has since changed is ignored, and the same video id is not looked up twice in a row. Nothing downloads until the user presses "Download & cut".
   The JSON is kept in `cc_download::InfoCache`: one private folder `clipcutter-info-<random>` (0700) in the temp folder, one `<id>.json` (0600, at most 8 MB) per video, used for at most 30 minutes (stream links in it expire after a few hours). Fetch times live in memory only; the folder is removed at app exit and by the startup sweep (after 30 minutes).
   **One YouTube look-up per video:** when a job starts and the automatic lookup left a fresh JSON for that id, the job skips its info step and logs "Using the video info from when you loaded it (N s ago)"; otherwise it looks the video up itself and keeps that JSON.
3. The user enters ranges; the UI validates them live with `cc_core::parse_ranges` (via a Tauri command).
4. `cc_download::download` downloads the full video into a private temp work folder as `<id>.mp4`. With a kept JSON it copies it into the work folder (`.info.json`, 0600) and runs `yt-dlp --load-info-json <absolute path>` instead of `-- <URL>`, so yt-dlp does not extract the page again; `-f` still selects the formats from the JSON's format list, and every other safety flag stays. If that run fails with an expired/refused stream link (HTTP 403/404/410, "unable to download video data", "Requested format is not available"), it falls back once to a normal URL download and logs why.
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
- **Limits:** at most 50 ranges; each range at least 0.1 s; end must not exceed the media duration (a range ending past the end is an error, not silently clamped); dissolve duration 0.1 to 5.0 s.
- **Logs** never include full command lines with user paths in release builds beyond what is needed; never cookies or tokens (there are none).

## Time ranges

Input text, one range per line (also accept commas or semicolons between ranges). Blank lines ignored.

- Timecode forms: `S`, `M:S`, `H:M:S`, each with up to 3 decimals (`.5`, `10.` and `0:10.` are accepted). The first field can be any size; later fields are 1–2 digits and below 60 (`1:2:3` = 1:02:03).
- A range is `start - end` (separators `-`, `–`, `—`, `−` (U+2212), U+2010–2012, U+FE58, U+FE63, U+FF0D or `to`; spaces optional). `end` may be `end` (meaning media duration). An end up to 0.5 s past the real duration is clamped to it (YouTube rounds durations); anything further is an error.
- Ranges are kept in the order typed (not sorted); overlaps are allowed (they are just separate clips).
- Precision: milliseconds.

## Output modes and transitions

- **Separate clips:** one file per range, `<title> - clip 01.mp4`. `fade_in` / `fade_out` apply to each clip's start and end. `between` does not apply.
- **Joined:** one file `<title> - edit.mp4` with ranges in order. `between` puts a cross dissolve (`xfade=transition=fade` + `acrossfade`) of `duration` between neighbours; each dissolve shortens the total by `duration`. `fade_in` fades from black (video `fade=t=in`, audio `afade=t=in`) at the start; `fade_out` fades to black at the end.
- **No ranges:** the whole video is saved as `<title>.mp4` (remuxed, no re-encode, unless fades are on).
- Dissolve duration must be shorter than half of the shortest clip that receives a dissolve or fade on both ends; otherwise `validate_plan` returns an error that names the clip.
- Encoding: H.264 `libx264 -preset veryfast -crf 18 -pix_fmt yuv420p`, AAC 192 kb/s, `-movflags +faststart`. Cuts are frame-accurate (re-encode). Video without audio: audio filters are skipped.
- Every clip is padded and then trimmed to its exact length on both streams (cloned last frame / silence), so clips stay in sync when the audio and video tracks of the source end at different times.
- Joined pipeline (bounded memory, at most two inputs per ffmpeg run): (1) each clip is cut and split into head, body and tail pieces (near-lossless H.264 + PCM in a private temp folder); (2) each dissolve is rendered from tail i and head i+1 (`xfade` + a sample-exact audio crossfade); (3) the concat demuxer (`-safe 1`, generated names only) plays body 1, dissolve 1, body 2, ... and one final encode applies the timeline fades. Cuts are counted in frames and audio samples. Peak memory is about 0.5 GB regardless of the number of ranges; temp disk is roughly proportional to the selected length.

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

- `jobId` is `null` for work outside a job (`video_info`, `update_ytdlp`, `check_ytdlp_update`, startup checks).
- `at` is milliseconds since 1970 (UTC).
- Text is cleaned before it is sent: ANSI codes stripped, at most 500 characters, the home folder shown as `~`, no URLs other than the canonical `https://www.youtube.com/watch?v=ID`, no cookie or authorization values.
- At most 20 events per second per run. Progress lines that repeat (yt-dlp `[download]` percentages, ffmpeg `frame=`/`time=` lines) are collapsed so at most one goes out every 2 s.
- yt-dlp's info lookup runs with `-v` so its steps (`[youtube] ...: Downloading webpage`, `[jsc:deno] Solving JS challenges`) reach the log; `[debug]` lines go out as level `debug`.
- Every event is also appended to the log file `<app log dir>/clipcutter.log` (macOS `~/Library/Logs/com.hurstsolutions.clipcutter/`, Windows `%LOCALAPPDATA%\com.hurstsolutions.clipcutter\logs\`). The file is capped at 2 MB and rotated once to `clipcutter.log.1`. Each line: `<ISO time> <level> <source> [job N] text`.

`job-progress` also carries, during the download stage, optional `downloadedBytes`, `totalBytes`, `speedBps` and `etaSecs` (any may be missing), and `message` names the current step in plain words ("Downloading video (1 of 2): 45 MB of 120 MB, 3.1 MB/s, about 25 s left", "Cutting clip 2 of 3", "Making the dissolve between clips 1 and 2", "Joining the clips").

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
| `tool_versions` | | `{ ytDlp, ffmpeg }` |
| `check_ytdlp_update` | | `{ current, latest, updateAvailable, checkedAt, error }` (below) |
| `update_ytdlp` | | `String` new version; refused when a fresh check says the copy is the latest |
| `read_log` | | `String`: the last 200 KB of the log file (both files if rotated) |
| `open_log_folder` | | `()` opens the log folder in Finder / Explorer |
| `diagnostics` | | `String`: plain-text report to paste into a bug report (below) |

`diagnostics` report: app version, OS name and version, CPU architecture (and whether the app runs translated under Rosetta), the path (home as `~`) and version of each bundled tool, the time each tool took to answer `--version`, whether the yt-dlp copy in the app data folder exists and is writable, whether it matches the bundled one, the latest yt-dlp release the app knows of and when it was checked, the quarantine attribute on macOS (`xattr -p com.apple.quarantine`), and the last 100 log lines. No URLs except canonical video URLs, no personal file names except under `~`.

`JobRequest`: `{ url, rangesText, mode: "separate"|"joined", fadeIn, fadeOut, between, dissolveSecs, outputDir }`.

## Sidecars and yt-dlp updates

- Bundled: `yt-dlp` (`yt-dlp_macos` universal / `yt-dlp.exe`), `ffmpeg`, `ffprobe` per target, as Tauri `externalBin` named `binaries/<name>-<target-triple>`.
- yt-dlp starts slowly on some Macs (15–20 s on an Intel Mac before it answers), and each extra look-up of the same video makes YouTube's "confirm you're not a bot" check more likely, so a job runs yt-dlp's page extraction once per video (see Pipeline). The bot check message says to wait a few minutes and try again, or update yt-dlp.
- YouTube changes often, so yt-dlp must be updatable without a new app release. On first use the app copies the bundled yt-dlp to `<app data>/bin/` and runs that copy; "Update yt-dlp" runs `yt-dlp -U` on that copy (yt-dlp verifies the download against the release checksums). If the copy is missing or fails to run, the bundled one is copied again.
- **Is a newer yt-dlp out?** yt-dlp has no "check only" mode, so `cc_download::latest_ytdlp_version` asks GitHub: `GET https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest` (that one URL, https only, no redirects, 10 s total, at most 1 MB, `User-Agent: ClipCutter/<version>`, the system's trust store). Only `tag_name` is read, and only if it looks like a yt-dlp version. `check_ytdlp_update` returns `{ current, latest, updateAvailable, checkedAt (ms since 1970), error }`; `updateAvailable` is true only when both versions are known, `latest` is newer and the copy is writable (otherwise `error` says why). The answer is cached for 6 hours (30 minutes after a failure) and only for the same copy version; a successful update refreshes it without asking GitHub again. Each real check is logged ("Checking for a newer yt-dlp", then "yt-dlp X is the latest" / "yt-dlp Y is available (you have X)" / "Could not check for a yt-dlp update: ...").
- The UI checks at startup (after `tool_versions`) and every 6 hours (30 minutes after a failure), never while a job or update runs (it checks right after instead). The "Update yt-dlp to <latest>" button is shown only when `updateAvailable`; the footer adds "· up to date" after a successful check with nothing newer, and nothing when the check failed (the reason is only in the log).
- The copy record marks the copy "updated" only when `yt-dlp -U` really changed it (version or file), so "yt-dlp is up to date" leaves it replaceable by the next app build.
- ffmpeg is GPL; it ships as a separate executable with its licence and a source link in `THIRD_PARTY_NOTICES.md`.

## Folder ownership (parallel work)

| Area | Owner |
| --- | --- |
| `crates/cc-core/` | core agent |
| `crates/cc-download/` | download agent |
| `crates/cc-job/`, `crates/cc-cli/` | integration agent |
| `app/` | app agent |
| `.github/`, `scripts/`, `THIRD_PARTY_NOTICES.md` | build agent |
| `docs/`, root `Cargo.toml`, `README.md` | project manager |
