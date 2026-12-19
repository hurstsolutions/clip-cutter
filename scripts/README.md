# scripts

| File | What it does |
| --- | --- |
| `fetch-sidecars.mjs` | Downloads the pinned yt-dlp, ffmpeg, ffprobe and deno for one or more target triples, checking every SHA-256: ffmpeg, ffprobe and deno into `app/src-tauri/binaries/` (Tauri `externalBin`), yt-dlp's onedir zip unpacked into `app/src-tauri/resources/yt-dlp-onedir/` (a Tauri resource; one platform per run). Tests: `node --test scripts/fetch-sidecars.test.mjs`. Run `node scripts/fetch-sidecars.mjs --help`. |
| `sidecars.lock.json` | The pins: exact GitHub release URL, SHA-256, version and licence of every sidecar per platform. |
| `macos-sign-sidecars.sh` | macOS release: re-signs the sidecars inside the built `.app` with their own entitlements (`entitlements/`), then re-seals the app. |
| `macos-smoke.sh` | macOS release: runs every sidecar from inside the `.app` (both slices of a universal build) and fails if one does not start. |
| `macos-make-dmg.sh` | macOS release: packs the re-signed `.app` into the dmg. |

## How to bump a sidecar

1. In `scripts/sidecars.lock.json`, change the tool's `version`, `source` and every artifact `url` to the new release (GitHub release assets only).
2. Re-hash: `node scripts/fetch-sidecars.mjs --update-lock --target all` (behind a proxy: `NODE_USE_ENV_PROXY=1`). This downloads every artifact and writes the new `sha256` values into the lock file.
3. Review the diff of `sidecars.lock.json`: only the bumped tool may change. Check the hashes against the checksums the project publishes (for example yt-dlp's `SHA2-256SUMS`). For yt-dlp this is a test: put the new release's `SHA2-256SUMS` and `SHA2-256SUMS.sig` in `crates/cc-download/tests/fixtures/release-<version>/`; `the_bundled_builds_are_the_signed_release` checks the signature with yt-dlp's key and every pinned hash against it.
4. Update the version, licence and source link in `THIRD_PARTY_NOTICES.md`.
5. ffmpeg/ffprobe on macOS: check the new builds' minimum macOS per architecture (`vtool -show-build` or `otool -l | grep -A4 LC_BUILD_VERSION`, field `minos`) and keep `app/src-tauri/Info.plist` (`LSMinimumSystemVersionByArchitecture`) and `bundle.macOS.minimumSystemVersion` in `tauri.conf.json` in step.
6. deno or yt-dlp on macOS: if a new build needs other hardened-runtime entitlements, change `scripts/entitlements/` (the release workflow's smoke step fails when one cannot start).
7. yt-dlp: the updater checks releases with yt-dlp's signing key in `crates/cc-download/src/ytdlp-signing-key.asc` (pinned by fingerprint in `openpgp.rs`). If yt-dlp ever changes its key (`public.key` in its repository), replace both, and the `release-*` test fixtures.
8. Fetch locally (`node scripts/fetch-sidecars.mjs --smoke`), run the tests, and run the Release workflow (`workflow_dispatch`) before merging.
