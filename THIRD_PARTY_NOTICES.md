# Third-party notices

ClipCutter itself is MIT licensed (see `LICENSE`). Its installers also contain
the third-party programs and libraries listed here. The helper programs
(yt-dlp, ffmpeg, ffprobe, deno) are **separate executables** that ClipCutter
starts as child processes. They are not linked into ClipCutter, and each one
keeps its own licence.

The exact versions, download URLs and SHA-256 hashes of the bundled helper
programs are pinned in
[`scripts/sidecars.lock.json`](scripts/sidecars.lock.json).
`scripts/fetch-sidecars.mjs` downloads them and checks the hashes.

---

## yt-dlp

- Version: 2026.12.12, the unpacked ("onedir") builds `yt-dlp_macos.zip`
  (universal2), `yt-dlp_win.zip` and `yt-dlp_linux.zip`, shipped unzipped as the
  folder `yt-dlp-onedir/` (the launcher plus `_internal/`) in the app's resources
- Project: https://github.com/yt-dlp/yt-dlp
- Source: https://github.com/yt-dlp/yt-dlp/tree/2026.12.12
- Licence: yt-dlp itself is **The Unlicense** (public domain dedication),
  https://unlicense.org/. yt-dlp's README notes that its PyInstaller-bundled
  executables include GPLv3+ licensed code, so each of these builds as a whole is
  under the **GPL-3.0-or-later** (https://www.gnu.org/licenses/gpl-3.0.html).

The builds are PyInstaller bundles. Their `_internal/` folder holds a Python
runtime (`Python` / `python3*.dll`, PSF-2.0) and libraries under their own
licences, including MIT, BSD, Apache-2.0, MPL-2.0 (certifi), OpenSSL,
curl/curl_cffi and public-domain code (SQLite), and the **yt-dlp-ejs**
challenge-solver scripts (https://github.com/yt-dlp/ejs, Unlicense, with bundled
MIT/BSD JavaScript libraries). The full list with every licence text ships with the
app as `yt-dlp-onedir/_internal/THIRD_PARTY_LICENSES.txt` (in `ClipCutter.app/
Contents/Resources/` on macOS, next to `ClipCutter.exe` on Windows); it is also at
[THIRD_PARTY_LICENSES.txt](https://github.com/yt-dlp/yt-dlp/blob/2026.12.12/THIRD_PARTY_LICENSES.txt).
The corresponding source is the yt-dlp source above plus the projects that file
lists; the build recipe is yt-dlp's public release workflow.

"Update yt-dlp" downloads a newer onedir build from the same project's GitHub
releases (checked against the release's signed `SHA2-256SUMS`) into the app data
folder; it carries its own `_internal/THIRD_PARTY_LICENSES.txt` under the same
terms.

## FFmpeg (ffmpeg and ffprobe)

- Version: FFmpeg **n7.1**, static builds from release
  [`n7.1-2`](https://github.com/shaka-project/static-ffmpeg-binaries/releases/tag/n7.1-2)
  of [shaka-project/static-ffmpeg-binaries](https://github.com/shaka-project/static-ffmpeg-binaries)
  (built from source in public GitHub Actions workflows)
- Project: https://ffmpeg.org/
- Licence: **GNU General Public License version 3 or later (GPL-3.0-or-later)**.
  These builds are configured with `--enable-gpl --enable-version3` and statically
  link GPL components (x264, x265), so the binaries as a whole are GPLv3.
  The full licence text is at https://www.gnu.org/licenses/gpl-3.0.html and is
  also printed by `ffmpeg -L`.
- Statically linked libraries (versions from the build recipe's `versions.txt`):
  x264 `a8b68ebf` (GPL-2.0-or-later), x265 3.5 (GPL-2.0-or-later),
  libvpx v1.13.0 (BSD-3-Clause), SVT-AV1 v1.7.0 (BSD-3-Clause-Clear),
  LAME 3.100 (LGPL-2.0-or-later), Opus v1.4 (BSD-3-Clause),
  Mbed TLS v3.4.1 (Apache-2.0).

ClipCutter uses ffmpeg and ffprobe only as separate programs. It does not link
against FFmpeg libraries, and the GPL does not extend to ClipCutter's own code.

### Corresponding source

You can get the complete corresponding source code of the bundled ffmpeg and
ffprobe binaries here:

1. FFmpeg n7.1:
   https://github.com/FFmpeg/FFmpeg/tree/n7.1
   (tarball: https://github.com/FFmpeg/FFmpeg/archive/refs/tags/n7.1.tar.gz;
   official release tarballs at https://ffmpeg.org/releases/).
2. The build scripts, configure flags and exact dependency versions:
   https://github.com/shaka-project/static-ffmpeg-binaries/tree/n7.1-2
   (`build-scripts/`, `versions.txt`; Apache-2.0).
3. The dependency sources at the versions listed above, from their upstream projects:
   x264 https://code.videolan.org/videolan/x264,
   x265 https://bitbucket.org/multicoreware/x265_git,
   libvpx https://github.com/webmproject/libvpx,
   SVT-AV1 https://gitlab.com/AOMediaCodec/SVT-AV1,
   LAME https://lame.sourceforge.io/,
   Opus https://github.com/xiph/opus,
   Mbed TLS https://github.com/Mbed-TLS/mbedtls.

If any of these links stops working, open an issue in the ClipCutter
repository. For at least three years after we distribute a release, we will
then give you the complete corresponding source for the ffmpeg and ffprobe
binaries in that release, at no charge beyond the cost of providing it.

## Deno

- Version: 2.9.9 (official release builds from https://github.com/denoland/deno/releases/tag/v2.9.9)
- Project: https://deno.com/ and https://github.com/denoland/deno
- Licence: **MIT**. Copyright 2018-2026 the Deno authors.
  https://github.com/denoland/deno/blob/v2.9.9/LICENSE.md
- Deno includes V8 (BSD-3-Clause) and many Rust crates under MIT, Apache-2.0 and
  similar permissive licences.

yt-dlp uses deno as its JavaScript runtime to solve YouTube's JavaScript challenges.

## Tauri

- Project: https://tauri.app/ and https://github.com/tauri-apps/tauri
- Licence: **MIT or Apache-2.0** (dual licensed).
- The ClipCutter binary is built with Tauri and its Rust crates, and with the
  `@tauri-apps/*` npm packages. These, and the other Rust crates and npm packages
  compiled into ClipCutter, use mostly MIT, Apache-2.0 or similar permissive
  licences. `Cargo.lock` and `app/package-lock.json` list the exact versions.

---

### MIT licence (for the MIT-licensed components above)

```
Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```
