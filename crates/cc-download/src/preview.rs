//! A small, low-quality copy of the video for the "Pick on video" tab (DESIGN.md "Preview").
//!
//! The copy is one file with video and audio (YouTube's format 18, 360p H.264 + AAC, when
//! there is one) downloaded with the same safety flags as every other yt-dlp run, from the
//! saved info JSON when there is one (no new YouTube look-up). It lives in one private folder
//! (`clipcutter-preview-<random>`, 0700 on unix) in the temp folder, at most one video at a
//! time. The folder is removed when the store is dropped or [`PreviewStore::clear`]ed (link
//! changed, app exit), and by the startup sweep after a crash.
//!
//! The webview plays the file through Tauri's asset protocol. Only a path that
//! [`PreviewStore::served`] confirms (the exact file this store recorded, a regular file
//! directly in its folder) may be added to the asset protocol's scope.
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cc_core::activity::{self, ActivityLine, Feed, Level, Sink, Source};

use crate::process::{self, Limits};
use crate::{
    common_args, exit_error, exit_text, js_runtime_args, parse_progress, remove_dir_all_retry,
    remove_file_retry, write_private, ytdlp_command, ytdlp_line, DlError, DlProgress, Input,
    ProgressTracker, TempRedirect, VideoUrl, DOWNLOAD_IDLE_TIMEOUT, INFO_JSON_FILE,
    MAX_SMALL_OUTPUT, PRINT_FILE, PROGRESS_TEMPLATE,
};

/// Name of the preview folder in the temp folder: this prefix and 12 random letters/digits.
pub const PREVIEW_DIR_PREFIX: &str = "clipcutter-preview-";

/// One file with audio, small: YouTube's 360p mp4 (format 18), else the smallest mp4 with
/// video and audio, else the smallest file with both (`worst` only picks formats that have
/// video and audio). AV1 is left out where it can be (the webview may not play it).
pub const PREVIEW_FORMAT: &str = "18/worst[ext=mp4][vcodec!^=av01]/worst[ext=mp4]/worst";

/// A preview larger than this is not downloaded (or is stopped and deleted).
pub const PREVIEW_MAX_BYTES: u64 = 300 * 1000 * 1000;
/// Videos longer than this get no preview (the timeline still works).
pub const PREVIEW_MAX_DURATION: Duration = Duration::from_secs(3 * 3600);

/// The preview is not downloaded: too long or too large. The message is for the user.
pub const PREVIEW_TOO_LONG: &str =
    "No preview: the video is live or longer than 3 hours. You can still use the timeline.";
pub const PREVIEW_TOO_BIG: &str =
    "No preview: it would be larger than 300 MB. You can still use the timeline.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewLimits {
    pub max_bytes: u64,
    pub max_duration: Duration,
}

impl Default for PreviewLimits {
    fn default() -> Self {
        Self {
            max_bytes: PREVIEW_MAX_BYTES,
            max_duration: PREVIEW_MAX_DURATION,
        }
    }
}

/// yt-dlp's arguments for the preview. `dir` is the store's private folder; the file name
/// comes only from the video id.
pub(crate) fn preview_args(
    ffmpeg: &Path,
    deno: Option<&Path>,
    input: Input,
    dir: &Path,
    limits: PreviewLimits,
) -> Vec<OsString> {
    let mut a = common_args();
    a.extend(js_runtime_args(deno));
    let s = |v: &str| OsString::from(v);
    a.extend([
        s("-f"),
        s(PREVIEW_FORMAT),
        // yt-dlp skips a file it knows is larger, and stops one that grows past it.
        s("--max-filesize"),
        s(&limits.max_bytes.to_string()),
        // Never for a video longer than the cap (when the info has a duration).
        s("--match-filters"),
        // `<=?`: a video whose length is unknown passes.
        s(&format!(
            "!is_live & duration <=? {}",
            limits.max_duration.as_secs()
        )),
        // A fallback format that is not mp4 is remuxed (no re-encode) so the webview gets mp4.
        s("--remux-video"),
        s("mp4"),
        s("--ffmpeg-location"),
    ]);
    a.push(ffmpeg.as_os_str().to_owned());
    a.push("--paths".into());
    a.push(dir.as_os_str().to_owned());
    a.extend([
        s("--output"),
        s("%(id)s.%(ext)s"),
        s("-v"),
        s("--no-mtime"),
        s("--no-simulate"),
        s("--newline"),
        s("--progress"),
        s("--progress-template"),
        s(PROGRESS_TEMPLATE),
        s("--print"),
        s(PRINT_FILE),
    ]);
    match input {
        Input::Url(url) => {
            a.push("--".into());
            a.push(url.canonical().into());
        }
        Input::InfoJson(file) => {
            debug_assert!(file.is_absolute());
            a.push("--load-info-json".into());
            a.push(file.as_os_str().to_owned());
        }
    }
    a
}

/// What yt-dlp said when it skipped the download without an error.
fn skipped_reason(line: &str) -> Option<&'static str> {
    if line.contains("larger than max-filesize") {
        Some(PREVIEW_TOO_BIG)
    } else if line.contains("does not pass filter") {
        Some(PREVIEW_TOO_LONG)
    } else {
        None
    }
}

/// Download the preview of `url` into `dir` (the store's folder from
/// [`PreviewStore::prepare`]). Returns the file's path.
///
/// `info_json`: yt-dlp's JSON from the look-up (`--load-info-json`, no new page extraction);
/// `duration`: the video's length from it, if known (a video longer than the cap is refused
/// before yt-dlp runs). Size cap: yt-dlp's `--max-filesize`, a size it reports that is larger
/// (the run is stopped; this sets `cancel`), and the file itself. The preview's `cancel` is
/// its own flag: it is set when the size cap stops the run.
#[allow(clippy::too_many_arguments)]
pub fn download_preview(
    ytdlp: &Path,
    ffmpeg: &Path,
    deno: Option<&Path>,
    url: &VideoUrl,
    info_json: Option<&str>,
    duration: Option<Duration>,
    dir: &Path,
    limits: PreviewLimits,
    cancel: &Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(DlProgress),
    activity: Sink,
) -> Result<PathBuf, DlError> {
    let mut feed = Feed::new(activity);
    if duration.is_some_and(|d| d > limits.max_duration) {
        feed.app("No preview: the video is longer than 3 hours");
        return Err(DlError::TooBig(PREVIEW_TOO_LONG.into()));
    }
    let work = dir
        .canonicalize()
        .map_err(|e| DlError::Io(format!("preview folder {}: {e}", dir.display())))?;
    let saved = match info_json {
        Some(json) => match write_private(&work.join(INFO_JSON_FILE), json) {
            Ok(p) => Some(p),
            Err(e) => {
                feed.push(ActivityLine::new(
                    Level::Warn,
                    Source::App,
                    format!("Could not use the saved video info for the preview ({e})"),
                ));
                None
            }
        },
        None => None,
    };
    let input = match &saved {
        Some(f) => {
            feed.app(format!(
                "Downloading a small preview of {} (from the video info already fetched)",
                url.canonical()
            ));
            Input::InfoJson(f)
        }
        None => {
            feed.app(format!(
                "Downloading a small preview of {}",
                url.canonical()
            ));
            Input::Url(url)
        }
    };
    let r = run_preview(
        ytdlp,
        &preview_args(ffmpeg, deno, input, &work, limits),
        url,
        &work,
        limits,
        cancel,
        on_progress,
        &mut feed,
    );
    if let Some(f) = saved {
        let _ = remove_file_retry(&f);
    }
    if r.is_err() {
        remove_all_in(&work);
    }
    r
}

#[allow(clippy::too_many_arguments)]
fn run_preview(
    ytdlp: &Path,
    args: &[OsString],
    url: &VideoUrl,
    work: &Path,
    limits: PreviewLimits,
    cancel: &Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(DlProgress),
    feed: &mut Feed,
) -> Result<PathBuf, DlError> {
    let tmp = TempRedirect::in_work(work);
    let cmd = ytdlp_command(ytdlp, args, tmp.path());
    let run_limits = Limits {
        timeout: None,
        idle_timeout: Some(DOWNLOAD_IDLE_TIMEOUT),
        max_stdout: MAX_SMALL_OUTPUT,
        step: "downloading the preview",
    };
    let mut tracker = ProgressTracker::default();
    tracker.set_streams(1);
    let mut reported: Option<PathBuf> = None;
    let mut skipped: Option<&'static str> = None;
    let mut too_big = false;
    let mut last = DlProgress::default();
    let result = process::run(cmd, run_limits, cancel, &mut |_, line| {
        if let Some(p) = parse_progress(line) {
            if p.total.is_some_and(|t| t > limits.max_bytes)
                || p.downloaded.is_some_and(|d| d > limits.max_bytes)
            {
                too_big = true;
                cancel.store(true, Ordering::SeqCst);
                return;
            }
            let moved = tracker.update(&p);
            last = DlProgress {
                fraction: moved.unwrap_or(last.fraction),
                stream: 1,
                streams: 1,
                downloaded_bytes: p.downloaded,
                total_bytes: p.total,
                speed_bps: p.speed,
                eta_secs: p.eta,
                merging: false,
                part: 0,
                parts: 0,
            };
            feed.push(ActivityLine::progress(
                Source::YtDlp,
                format!("Preview: {}", last.describe()),
            ));
            if moved.is_some() {
                on_progress(last);
            }
        } else if let Some(path) = line.strip_prefix("CCFILE ") {
            reported = Some(PathBuf::from(path.trim()));
        } else {
            if let Some(why) = skipped_reason(line) {
                skipped = Some(why);
            }
            feed.push(ytdlp_line(line));
        }
    });
    drop(tmp);
    let done = match result {
        Ok(d) => d,
        Err(DlError::Cancelled) if too_big => {
            feed.app("The preview was stopped: it is larger than 300 MB");
            return Err(DlError::TooBig(PREVIEW_TOO_BIG.into()));
        }
        Err(e) => return Err(e),
    };
    if !done.status.success() {
        feed.push(ActivityLine::new(
            Level::Warn,
            Source::App,
            exit_text(&done),
        ));
        return Err(exit_error(&done));
    }
    if let Some(why) = skipped {
        feed.app(why);
        return Err(DlError::TooBig(why.into()));
    }
    let expected = work.join(format!("{}.mp4", url.id));
    let found = reported
        .into_iter()
        .chain(std::iter::once(expected))
        .find_map(|c| checked_preview(work, &url.id, &c));
    let Some(path) = found else {
        return Err(DlError::Ytdlp(
            "yt-dlp finished but the preview file was not found.".into(),
        ));
    };
    let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    if bytes > limits.max_bytes {
        feed.app("The preview is larger than 300 MB; it was deleted");
        return Err(DlError::TooBig(PREVIEW_TOO_BIG.into()));
    }
    feed.app(format!(
        "Preview ready ({}) in {}",
        crate::format_bytes(bytes),
        activity::elapsed_text(done.elapsed)
    ));
    on_progress(DlProgress {
        fraction: 1.0,
        ..last
    });
    Ok(path)
}

/// `path` canonicalized, if it is exactly `<dir>/<id>.mp4`, a regular file (not a link).
/// `dir` must be canonical.
pub(crate) fn checked_preview(dir: &Path, id: &str, path: &Path) -> Option<PathBuf> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let p = path.canonicalize().ok()?;
    let ok = p.parent() == Some(dir)
        && p.file_name().and_then(|n| n.to_str()) == Some(format!("{id}.mp4").as_str());
    ok.then_some(p)
}

/// Remove everything inside `dir` (not `dir` itself). Links are removed, never followed.
fn remove_all_in(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() => {
                let _ = remove_dir_all_retry(&p);
            }
            Ok(_) => {
                let _ = remove_file_retry(&p);
            }
            Err(_) => {}
        }
    }
}

/// The preview that is ready.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewFile {
    pub id: String,
    /// Canonical path of `<preview folder>/<id>.mp4`.
    pub path: PathBuf,
    pub bytes: u64,
}

#[derive(Default)]
struct Inner {
    dir: Option<tempfile::TempDir>,
    current: Option<PreviewFile>,
}

/// The app's one preview folder and the preview in it (at most one video).
pub struct PreviewStore {
    root: PathBuf,
    inner: Mutex<Inner>,
}

impl Default for PreviewStore {
    /// In the OS temp folder, like the job work folders.
    fn default() -> Self {
        Self::new(std::env::temp_dir())
    }
}

impl PreviewStore {
    /// The folder is created in `root` on the first [`prepare`](Self::prepare).
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            inner: Mutex::new(Inner::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The preview folder, if it was created.
    pub fn dir(&self) -> Option<PathBuf> {
        self.lock().dir.as_ref().map(|d| d.path().to_path_buf())
    }

    /// An empty preview folder for a new download (canonical path). Anything in it before
    /// (another video's preview, leftovers) is deleted.
    pub fn prepare(&self) -> std::io::Result<PathBuf> {
        let mut g = self.lock();
        g.current = None;
        if g.dir.as_ref().is_none_or(|d| !d.path().is_dir()) {
            g.dir = Some(private_dir(&self.root)?);
        }
        let dir = g.dir.as_ref().expect("set above").path().canonicalize()?;
        remove_all_in(&dir);
        Ok(dir)
    }

    /// Record the downloaded file as the preview of `id`. Refused unless it is exactly
    /// `<folder>/<id>.mp4`, a regular file.
    pub fn keep(&self, id: &str, path: &Path) -> Result<PreviewFile, DlError> {
        let mut g = self.lock();
        let dir = g
            .dir
            .as_ref()
            .and_then(|d| d.path().canonicalize().ok())
            .ok_or_else(|| DlError::Io("the preview folder is gone".into()))?;
        let p = checked_preview(&dir, id, path)
            .ok_or_else(|| DlError::Io("the preview file is not in the preview folder".into()))?;
        let bytes = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        let f = PreviewFile {
            id: id.to_string(),
            path: p,
            bytes,
        };
        g.current = Some(f.clone());
        Ok(f)
    }

    /// The preview of `id`, if it is ready and its file is still there.
    pub fn get(&self, id: &str) -> Option<PreviewFile> {
        let mut g = self.lock();
        let cur = g.current.clone()?;
        if cur.id != id {
            return None;
        }
        let dir = g.dir.as_ref()?.path().canonicalize().ok()?;
        if checked_preview(&dir, id, &cur.path).as_deref() == Some(cur.path.as_path()) {
            Some(cur)
        } else {
            g.current = None;
            None
        }
    }

    /// `path` (canonicalized) if it is the preview file this store recorded and that file is
    /// still a regular file in the preview folder: the only path that may be served to the
    /// webview.
    pub fn served(&self, path: &Path) -> Option<PathBuf> {
        let g = self.lock();
        let cur = g.current.as_ref()?;
        let dir = g.dir.as_ref()?.path().canonicalize().ok()?;
        let p = checked_preview(&dir, &cur.id, path)?;
        (p == cur.path).then_some(p)
    }

    /// Delete the preview and the folder (link changed, after a while, app exit).
    pub fn clear(&self) {
        let mut g = self.lock();
        g.current = None;
        if let Some(d) = g.dir.take() {
            let p = d.path().to_path_buf();
            if d.close().is_err() {
                let _ = remove_dir_all_retry(&p);
            }
        }
    }
}

impl Drop for PreviewStore {
    fn drop(&mut self) {
        self.clear();
    }
}

/// A new `clipcutter-preview-<random>` folder in `root`, private (0700 on unix).
fn private_dir(root: &Path) -> std::io::Result<tempfile::TempDir> {
    let mut b = tempfile::Builder::new();
    b.prefix(PREVIEW_DIR_PREFIX).rand_bytes(12);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        b.permissions(std::fs::Permissions::from_mode(0o700));
    }
    b.tempdir_in(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "dQw4w9WgXcQ";

    fn strs(a: &[OsString]) -> Vec<String> {
        a.iter().map(|s| s.to_str().unwrap().to_string()).collect()
    }

    fn url() -> VideoUrl {
        VideoUrl { id: ID.into() }
    }

    #[test]
    fn preview_args_are_safe_and_small() {
        let lim = PreviewLimits::default();
        let a = strs(&preview_args(
            Path::new("/opt/ff/ffmpeg"),
            Some(Path::new("/opt/deno/deno")),
            Input::Url(&url()),
            Path::new("/tmp/p%(id)s"),
            lim,
        ));
        for f in [
            "--ignore-config",
            "--no-plugin-dirs",
            "--no-playlist",
            "--no-exec",
            "--no-cookies",
            "--no-cookies-from-browser",
            "--no-cache-dir",
            "--restrict-filenames",
            "--no-js-runtimes",
        ] {
            assert!(a.iter().any(|x| x == f), "missing {f}: {a:?}");
        }
        assert!(!a.iter().any(|x| x == "--exec" || x.starts_with("--exec=")));
        let after = |flag: &str| a[a.iter().position(|x| x == flag).unwrap() + 1].clone();
        assert_eq!(after("-f"), PREVIEW_FORMAT);
        assert!(PREVIEW_FORMAT.starts_with("18/"));
        assert_eq!(after("--max-filesize"), "300000000");
        assert_eq!(after("--match-filters"), "!is_live & duration <=? 10800");
        assert_eq!(after("--ffmpeg-location"), "/opt/ff/ffmpeg");
        assert_eq!(after("--paths"), "/tmp/p%(id)s");
        assert_eq!(after("--output"), "%(id)s.%(ext)s");
        assert_eq!(after("--remux-video"), "mp4");
        // Never the full-quality merge.
        assert!(!a.iter().any(|x| x == "--merge-output-format"));
        let dd = a.iter().position(|x| x == "--").unwrap();
        assert_eq!(a[dd + 1..], [url().canonical()]);
        assert_eq!(a.iter().filter(|x| x.contains("youtube.com")).count(), 1);
    }

    #[test]
    fn preview_args_from_info_json() {
        let json = std::path::absolute("/tmp/p/.info.json").unwrap();
        let a = strs(&preview_args(
            Path::new("ffmpeg"),
            None,
            Input::InfoJson(&json),
            Path::new("/tmp/p"),
            PreviewLimits {
                max_bytes: 5,
                max_duration: Duration::from_secs(60),
            },
        ));
        assert!(!a.iter().any(|x| x == "--" || x.contains("youtube.com")));
        assert_eq!(
            a[a.len() - 2..],
            ["--load-info-json".to_string(), json.display().to_string()]
        );
        let after = |flag: &str| a[a.iter().position(|x| x == flag).unwrap() + 1].clone();
        assert_eq!(after("--max-filesize"), "5");
        assert_eq!(after("--match-filters"), "!is_live & duration <=? 60");
    }

    #[test]
    fn skipped_lines() {
        assert_eq!(
            skipped_reason(
                "[download] File is larger than max-filesize (400 bytes > 5 bytes). Aborting."
            ),
            Some(PREVIEW_TOO_BIG)
        );
        assert_eq!(
            skipped_reason("[download] T does not pass filter (duration <=? 10800), skipping .."),
            Some(PREVIEW_TOO_LONG)
        );
        assert_eq!(skipped_reason("[info] Downloading 1 format(s): 18"), None);
    }

    #[test]
    fn store_makes_a_private_folder_and_keeps_one_file() {
        let root = tempfile::tempdir().unwrap();
        let s = PreviewStore::new(root.path());
        assert!(s.dir().is_none());
        let dir = s.prepare().unwrap();
        let name = dir.file_name().unwrap().to_str().unwrap().to_string();
        let rest = name.strip_prefix(PREVIEW_DIR_PREFIX).unwrap();
        assert_eq!(rest.len(), 12);
        assert!(rest.bytes().all(|b| b.is_ascii_alphanumeric()));
        assert_eq!(
            dir.parent(),
            Some(root.path().canonicalize().unwrap().as_path())
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
        let f = dir.join(format!("{ID}.mp4"));
        std::fs::write(&f, b"mp4").unwrap();
        let kept = s.keep(ID, &f).unwrap();
        assert_eq!(kept.path, f);
        assert_eq!(kept.bytes, 3);
        assert_eq!(s.get(ID), Some(kept.clone()));
        assert_eq!(s.get("AAAAAAAAAAA"), None);
        // The next download empties the folder first.
        let dir2 = s.prepare().unwrap();
        assert_eq!(dir2, dir);
        assert!(!f.exists());
        assert_eq!(s.get(ID), None);
    }

    #[test]
    fn only_the_recorded_file_is_served() {
        let root = tempfile::tempdir().unwrap();
        let s = PreviewStore::new(root.path());
        let dir = s.prepare().unwrap();
        let f = dir.join(format!("{ID}.mp4"));
        std::fs::write(&f, b"mp4").unwrap();
        // Nothing recorded yet.
        assert_eq!(s.served(&f), None);
        s.keep(ID, &f).unwrap();
        assert_eq!(s.served(&f), Some(f.clone()));
        // Another file in the folder, a file elsewhere, `..` tricks: refused.
        let other = dir.join("AAAAAAAAAAA.mp4");
        std::fs::write(&other, b"x").unwrap();
        assert_eq!(s.served(&other), None);
        let outside = root.path().join(format!("{ID}.mp4"));
        std::fs::write(&outside, b"x").unwrap();
        assert_eq!(s.served(&outside), None);
        let dotdot = dir
            .join("..")
            .join(dir.file_name().unwrap())
            .join(format!("{ID}.mp4"));
        assert_eq!(
            s.served(&dotdot),
            Some(f.clone()),
            "same file, canonicalized"
        );
        assert_eq!(s.served(Path::new("/etc/passwd")), None);
        // Keeping something that is not `<folder>/<id>.mp4` is refused.
        assert!(s.keep(ID, &outside).is_err());
        assert!(s.keep("AAAAAAAAAAA", &f).is_err());
        assert!(s.keep(ID, &dir.join("x.mp4")).is_err());
        // The file swapped for a link: no longer served.
        #[cfg(unix)]
        {
            std::fs::remove_file(&f).unwrap();
            std::os::unix::fs::symlink(&outside, &f).unwrap();
            assert_eq!(s.served(&f), None);
            assert_eq!(s.get(ID), None);
            assert!(s.keep(ID, &f).is_err());
        }
    }

    #[test]
    fn clear_and_drop_delete_the_folder() {
        let root = tempfile::tempdir().unwrap();
        let s = PreviewStore::new(root.path());
        let dir = s.prepare().unwrap();
        let f = dir.join(format!("{ID}.mp4"));
        std::fs::write(&f, b"mp4").unwrap();
        s.keep(ID, &f).unwrap();
        s.clear();
        assert!(!dir.exists());
        assert_eq!(s.get(ID), None);
        assert_eq!(s.served(&f), None);
        let dir = s.prepare().unwrap();
        drop(s);
        assert!(!dir.exists());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn too_long_is_refused_before_ytdlp_runs() {
        let root = tempfile::tempdir().unwrap();
        let e = download_preview(
            Path::new("/nonexistent/yt-dlp"),
            Path::new("ffmpeg"),
            None,
            &url(),
            None,
            Some(Duration::from_secs(3 * 3600 + 1)),
            root.path(),
            PreviewLimits::default(),
            &Arc::new(AtomicBool::new(false)),
            &mut |_| {},
            &mut activity::discard,
        )
        .unwrap_err();
        assert_eq!(e, DlError::TooBig(PREVIEW_TOO_LONG.into()));
    }
}
