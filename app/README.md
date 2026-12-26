# ClipCutter app

Tauri 2 desktop app. `src/` is the TypeScript UI (Vite, no framework);
`src-tauri/` is the Rust side (commands, job runner thread, `job-progress` events).
The spec is `../docs/DESIGN.md`.

## Prerequisites

- Rust (stable) and Node.js 22+.
- Linux: the Tauri system packages (`libwebkit2gtk-4.1-dev`, `libgtk-3-dev`,
  `librsvg2-dev`, `libayatana-appindicator3-dev`, `build-essential`, ...).
- `ffmpeg`/`ffprobe` on PATH, and ideally `yt-dlp` and `deno` (yt-dlp needs a
  JavaScript runtime for YouTube).

## Run in dev

```sh
cd app
npm ci
scripts/dev-sidecars.sh        # links ffmpeg, ffprobe, yt-dlp, deno into src-tauri/binaries/
npx tauri dev                  # or: cargo tauri dev
```

`dev-sidecars.sh` names the tools `binaries/<name>-<target-triple>` (on Linux `binaries/clipcutter-<name>-<target-triple>`, see `src-tauri/tauri.linux.conf.json`) as Tauri's
`externalBin` expects (the folder is gitignored; CI fetches pinned release
binaries instead). If `yt-dlp` or `deno` is not on PATH it writes a stub that
fails when run, so the app still builds. Use `--copy` to copy instead of link.

At build time Tauri copies the sidecars next to the app executable without the
triple suffix (`target/debug/ffmpeg`); the app looks for them there. On first use
yt-dlp is copied into the app data folder (`<app data>/bin/`) so "Update yt-dlp"
can replace it.

## Checks

```sh
npm test                                              # vitest: UI logic and DOM wiring
npm run build                                         # tsc + vite build into dist/
cargo test -p clipcutter-app                          # Rust: request checks, job runner, paths
cargo clippy -p clipcutter-app --all-targets -- -D warnings
npx tauri build --debug --no-bundle                   # debug app binary
```

## Security notes

- Strict CSP in `src-tauri/tauri.conf.json`: scripts and styles only from the app,
  images from the app and `https://i.ytimg.com` (thumbnails), IPC only.
- The webview has no shell, fs, opener or dialog permissions. `build.rs` declares
  the app's own commands so each needs an explicit permission
  (`src-tauri/capabilities/default.json`); the folder dialog and "Show in folder"
  are done in Rust.
- `reveal_output` only accepts files this process wrote during the session.
- All text from Rust or yt-dlp is inserted with `textContent`.
