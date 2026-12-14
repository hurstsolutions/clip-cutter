# scripts

| File | What it does |
| --- | --- |
| `fetch-sidecars.mjs` | Downloads the pinned yt-dlp, ffmpeg, ffprobe and deno for one or more target triples into `app/src-tauri/binaries/` (Tauri `externalBin`), checking every SHA-256. Run `node scripts/fetch-sidecars.mjs --help`. |
| `sidecars.lock.json` | The pins: exact GitHub release URL, SHA-256, version and licence of every sidecar per platform. |
| `macos-sign-sidecars.sh` | macOS release: re-signs the sidecars inside the built `.app` with their own entitlements (`entitlements/`), then re-seals the app. |
| `macos-smoke.sh` | macOS release: runs every sidecar from inside the `.app` (both slices of a universal build) and fails if one does not start. |
| `macos-make-dmg.sh` | macOS release: packs the re-signed `.app` into the dmg. |

## How to bump a sidecar

1. In `scripts/sidecars.lock.json`, change the tool's `version`, `source` and every artifact `url` to the new release (GitHub release assets only).
2. Re-hash: `node scripts/fetch-sidecars.mjs --update-lock --target all` (behind a proxy: `NODE_USE_ENV_PROXY=1`). This downloads every artifact and writes the new `sha256` values into the lock file.
3. Review the diff of `sidecars.lock.json`: only the bumped tool may change. Check the hashes against the checksums the project publishes (for example yt-dlp's `SHA2-256SUMS`).
4. Update the version, licence and source link in `THIRD_PARTY_NOTICES.md`.
5. ffmpeg/ffprobe on macOS: check the new builds' minimum macOS per architecture (`vtool -show-build` or `otool -l | grep -A4 LC_BUILD_VERSION`, field `minos`) and keep `app/src-tauri/Info.plist` (`LSMinimumSystemVersionByArchitecture`) and `bundle.macOS.minimumSystemVersion` in `tauri.conf.json` in step.
6. deno or yt-dlp on macOS: if a new build needs other hardened-runtime entitlements, change `scripts/entitlements/` (the release workflow's smoke step fails when one cannot start).
7. Fetch locally (`node scripts/fetch-sidecars.mjs --smoke`), run the tests, and run the Release workflow (`workflow_dispatch`) before merging.
