# ClipCutter

A desktop app for macOS and Windows that downloads a video from a YouTube link, cuts it into the time ranges you type, and saves the clips, with optional cross dissolves.

> **Status:** in development. Test builds (pre-releases) are on the Releases page; the newest is the one to try.

## What it does

- Paste a YouTube link: the title and length load by themselves (this can take a few seconds the first time).
- Type time ranges, one per line:

  ```
  0:10 - 0:25
  1:02:03.5 - 1:02:30
  4:10 - end
  ```

  Leave the box empty to save the whole video.
- Choose **Separate clips** (one file per range) or **One joined video** (ranges in the order typed).
- Optional: fade in from black, fade out to black, and cross dissolves between clips, with an adjustable length (0.1–5 s).
- Click **Download & cut**. Nothing downloads until you do.
- **Update yt-dlp** keeps downloads working when YouTube changes, without a new app release. It downloads the new build from yt-dlp's GitHub releases and checks it against the release's signed checksums before switching to it.

Cuts are frame-accurate (re-encoded to H.264/AAC MP4). Files are never overwritten: a name that's taken gets ` (2)`, ` (3)` and so on.

## Install

Test builds are on the [Releases](https://github.com/hurstsolutions/clip-cutter/releases) page. They are not code-signed:

- **macOS:** open the `.dmg`, drag ClipCutter to Applications. If macOS blocks it: System Settings > Privacy & Security > Open Anyway.
- **Windows:** run the `-setup.exe` or `.msi`. If SmartScreen appears: More info > Run anyway.

Check a download against `SHA256SUMS.txt` from the same release:

- macOS: `shasum -a 256 ClipCutter_*.dmg`
- Windows (PowerShell): `Get-FileHash .\ClipCutter_*-setup.exe -Algorithm SHA256`

## Build from source

See [`app/README.md`](app/README.md). The design is in [`docs/DESIGN.md`](docs/DESIGN.md).

## Responsible use

Only download videos you own or have permission to download. Respect copyright and YouTube's Terms of Service.

## Licence

MIT for ClipCutter's own code. The app bundles [yt-dlp](https://github.com/yt-dlp/yt-dlp) and [FFmpeg](https://ffmpeg.org) as separate programs under their own licences; see [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).
