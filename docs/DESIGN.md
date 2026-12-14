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
2. `cc_download::fetch_info` runs `yt-dlp --dump-single-json` and returns title, id and duration.
3. The user enters ranges; the UI validates them live with `cc_core::parse_ranges` (via a Tauri command).
4. `cc_download::download` downloads the full video into a private temp work folder as `<id>.mp4`.
5. `cc_core::probe` reads duration, audio presence, size and frame rate with ffprobe.
6. `cc_core::validate_plan` and `cc_core::build_jobs` produce one or more ffmpeg jobs.
7. `cc_core::run_ffmpeg` runs each job, reporting progress from `-progress pipe:1`.
8. Outputs go to the chosen output folder. The temp folder is deleted afterwards (also on error and cancel).

## Rules every module follows

- **No shell, ever.** Processes are started with `std::process::Command` and an argument vector. User text never becomes an option: the URL is passed after `--`.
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
| `update_ytdlp` | | `String` new version |

`JobRequest`: `{ url, rangesText, mode: "separate"|"joined", fadeIn, fadeOut, between, dissolveSecs, outputDir }`.

## Sidecars and yt-dlp updates

- Bundled: `yt-dlp` (`yt-dlp_macos` universal / `yt-dlp.exe`), `ffmpeg`, `ffprobe` per target, as Tauri `externalBin` named `binaries/<name>-<target-triple>`.
- YouTube changes often, so yt-dlp must be updatable without a new app release. On first use the app copies the bundled yt-dlp to `<app data>/bin/` and runs that copy; "Update yt-dlp" runs `yt-dlp -U` on that copy (yt-dlp verifies the download against the release checksums). If the copy is missing or fails to run, the bundled one is copied again.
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
