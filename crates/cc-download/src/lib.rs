//! YouTube URL validation and yt-dlp for ClipCutter. See docs/DESIGN.md.
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use cc_core::activity::{self, ActivityLine, Feed, Level, Sink, Source};

mod info_cache;
mod latest;
mod process;

pub use info_cache::{CachedInfo, InfoCache, INFO_DIR_PREFIX, INFO_MAX_AGE};
pub use latest::{
    is_newer, latest_ytdlp_version, parse_latest_release, CHECK_TIMEOUT, LATEST_RELEASE_URL,
    MAX_RESPONSE_BYTES,
};

use process::{Limits, Stream};

#[derive(Debug, thiserror::Error, Clone, PartialEq)]
pub enum DlError {
    #[error("{0}")]
    BadUrl(String),
    #[error("yt-dlp failed: {0}")]
    Ytdlp(String),
    #[error("video unavailable: {0}")]
    Unavailable(String),
    /// A run took too long; the text says which step and after how long.
    #[error("{0}")]
    Timeout(String),
    #[error("cancelled")]
    Cancelled,
    #[error("io: {0}")]
    Io(String),
    /// Asking GitHub for the latest yt-dlp failed (offline, rate-limited, a bad answer).
    #[error("{0}")]
    Network(String),
    /// `error`, with the last lines the tool printed to stderr (cleaned, at most
    /// [`activity::TAIL_LINES`]) for the details and the log.
    #[error("{error}")]
    WithOutput { error: Box<DlError>, output: String },
}

impl DlError {
    /// Attach the last lines of a tool's stderr (`raw`). Nothing is attached when it is empty.
    pub fn with_output(self, raw: &str) -> DlError {
        let output = activity::tail_lines(raw, activity::TAIL_LINES);
        if output.is_empty() || matches!(self, DlError::Cancelled) {
            return self;
        }
        DlError::WithOutput {
            error: Box::new(self.base().clone()),
            output,
        }
    }

    /// The error without the attached tool output.
    pub fn base(&self) -> &DlError {
        match self {
            DlError::WithOutput { error, .. } => error.base(),
            e => e,
        }
    }

    /// The tool's last stderr lines, if attached.
    pub fn output(&self) -> Option<&str> {
        match self {
            DlError::WithOutput { output, .. } => Some(output),
            _ => None,
        }
    }
}

/// A validated single-video URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoUrl {
    pub id: String,
}

impl VideoUrl {
    /// `https://www.youtube.com/watch?v=<id>`
    pub fn canonical(&self) -> String {
        format!("https://www.youtube.com/watch?v={}", self.id)
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct VideoInfo {
    pub id: String,
    pub title: String,
    pub duration: Option<Duration>,
    pub thumbnail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DlProgress {
    /// 0.0..=1.0 across all streams yt-dlp downloads (video + audio), best effort.
    pub fraction: f32,
    /// The stream being downloaded (1-based) and how many there are (video, then audio).
    pub stream: usize,
    pub streams: usize,
    /// Bytes of the current stream so far and in all (or yt-dlp's estimate), if known.
    pub downloaded_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    /// Current speed in bytes per second and yt-dlp's estimate of the time left for this
    /// stream, if known.
    pub speed_bps: Option<f64>,
    pub eta_secs: Option<f64>,
    /// All streams are in; yt-dlp is merging them into one file.
    pub merging: bool,
}

impl DlProgress {
    /// The step in plain words: "Downloading video (1 of 2): 45 MB of 120 MB, 3.1 MB/s,
    /// about 25 s left", "Merging video and audio into one file".
    pub fn describe(&self) -> String {
        if self.merging {
            return "Merging video and audio into one file".into();
        }
        let what = match (self.stream.max(1), self.streams.max(1)) {
            (_, 1) => "Downloading video".to_string(),
            (1, 2) => "Downloading video (1 of 2)".to_string(),
            (_, 2) => "Downloading audio (2 of 2)".to_string(),
            (i, n) => format!("Downloading stream {i} of {n}"),
        };
        let mut parts = Vec::new();
        match (self.downloaded_bytes, self.total_bytes) {
            (Some(d), Some(t)) => parts.push(format!("{} of {}", format_bytes(d), format_bytes(t))),
            (Some(d), None) => parts.push(format_bytes(d)),
            _ => {}
        }
        if let Some(s) = self.speed_bps.filter(|s| *s >= 1.0) {
            parts.push(format!("{}/s", format_bytes(s as u64)));
        }
        if let Some(e) = self.eta_secs {
            parts.push(format!("about {} left", format_eta(e)));
        }
        if parts.is_empty() {
            what
        } else {
            format!("{what}: {}", parts.join(", "))
        }
    }
}

/// "850 B", "120 KB", "3.1 MB", "45 MB", "1.2 GB" (decimal units, as Finder and Explorer's
/// download dialogs use).
pub fn format_bytes(b: u64) -> String {
    let f = b as f64;
    if b < 1000 {
        format!("{b} B")
    } else if f < 1e6 {
        format!("{:.0} KB", f / 1e3)
    } else if f < 9.95e6 {
        format!("{:.1} MB", f / 1e6)
    } else if f < 1e9 {
        format!("{:.0} MB", f / 1e6)
    } else {
        format!("{:.1} GB", f / 1e9)
    }
}

/// "25 s", "4 min", "1 h 5 min".
pub fn format_eta(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min", (s + 30) / 60)
    } else {
        let m = (s + 30) / 60;
        format!("{} h {} min", m / 60, m % 60)
    }
}

// ---------------------------------------------------------------------------
// URL validation
// ---------------------------------------------------------------------------

const MAX_URL_LEN: usize = 2048;
const HOSTS: [&str; 5] = [
    "youtube.com",
    "www.youtube.com",
    "m.youtube.com",
    "music.youtube.com",
    "youtu.be",
];

fn bad(msg: &str) -> DlError {
    DlError::BadUrl(msg.to_string())
}

fn is_video_id(s: &str) -> bool {
    s.len() == 11
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Accept only a single YouTube video URL (DESIGN.md "Rules") and return its id.
pub fn validate_url(s: &str) -> Result<VideoUrl, DlError> {
    if s.len() > MAX_URL_LEN * 4 {
        return Err(bad("That link is too long."));
    }
    let s = s.trim();
    if s.is_empty() {
        return Err(bad("Paste a YouTube video link."));
    }
    if s.chars().count() > MAX_URL_LEN {
        return Err(bad("That link is too long."));
    }
    // ASCII only: rules out IDNs / homoglyph hosts and bidi tricks. Also no
    // whitespace or control characters anywhere inside.
    if !s.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(bad(
            "The link contains spaces or characters that are not allowed.",
        ));
    }
    if s.contains('\\') {
        return Err(bad("The link contains characters that are not allowed."));
    }

    let (scheme, rest) = s
        .split_once("://")
        .ok_or_else(|| bad("Enter a full link starting with https://"))?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return Err(bad("Only https:// YouTube links are supported."));
    }
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, rest) = rest.split_at(auth_end);
    if authority.contains('@') {
        return Err(bad("Links with a user name are not supported."));
    }
    if authority.contains(':') {
        return Err(bad("Links with a port number are not supported."));
    }
    let host = authority.to_ascii_lowercase();
    if !HOSTS.contains(&host.as_str()) {
        return Err(bad("Only youtube.com and youtu.be links are supported."));
    }
    // Drop the fragment, split off the query.
    let rest = rest.split_once('#').map_or(rest, |(a, _)| a);
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let path = path
        .strip_suffix('/')
        .filter(|p| !p.is_empty())
        .unwrap_or(path);

    let id = if host == "youtu.be" {
        path.strip_prefix('/').filter(|p| !p.contains('/'))
    } else if path == "/watch" {
        let mut ids = query.split('&').filter_map(|kv| kv.strip_prefix("v="));
        match (ids.next(), ids.next()) {
            (Some(id), None) => Some(id),
            (Some(_), Some(_)) => return Err(bad("The link names more than one video.")),
            (None, _) if query.split('&').any(|kv| kv.starts_with("list=")) => {
                return Err(bad(
                    "Playlist links are not supported; open one video and copy its link.",
                ))
            }
            (None, _) => None,
        }
    } else {
        ["/shorts/", "/live/", "/embed/"]
            .iter()
            .find_map(|p| path.strip_prefix(p))
            .filter(|id| !id.contains('/'))
    };
    let id = match id {
        Some(id) if is_video_id(id) => id,
        Some(_) => return Err(bad("The video id in the link is not valid.")),
        None if path.starts_with("/playlist") => {
            return Err(bad(
                "Playlist links are not supported; open one video and copy its link.",
            ))
        }
        None => return Err(bad("This is not a link to a single YouTube video.")),
    };

    // Defence in depth: a standard parser must agree on the host.
    let parsed = url::Url::parse(s).map_err(|_| bad("The link is not a valid URL."))?;
    if parsed.host_str() != Some(host.as_str())
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
    {
        return Err(bad("Only youtube.com and youtu.be links are supported."));
    }
    Ok(VideoUrl { id: id.to_string() })
}

// ---------------------------------------------------------------------------
// yt-dlp arguments
// ---------------------------------------------------------------------------

/// Prefer H.264 + AAC (mp4/m4a) at up to 1080p: they merge into mp4 without
/// re-encoding and play everywhere (QuickTime cannot play VP9/AV1, and the
/// "no ranges" mode remuxes without re-encoding). Then VP9 (or VP8) up to
/// 1080p, then any other video codec up to 1080p, then a single pre-merged
/// file (capped first, then anything).
///
/// AV1 is excluded from every alternative: the bundled ffmpeg has no AV1
/// decoder, so an AV1 download could not be cut. A format whose codec yt-dlp
/// does not know is excluded too (`!^=` without `?` fails on a missing field).
pub(crate) const FORMAT: &str = "bv*[vcodec^=avc1][height<=1080]+ba[ext=m4a]\
/bv*[vcodec^=vp][height<=1080]+ba\
/bv*[vcodec!^=av01][height<=1080]+ba\
/b[vcodec!^=av01][height<=1080]\
/b[vcodec!^=av01]";
const PROGRESS_TEMPLATE: &str =
    "download:CCPROG %(progress.status)s %(progress.downloaded_bytes)s \
%(progress.total_bytes)s %(progress.total_bytes_estimate)s %(progress.fragment_index)s \
%(progress.fragment_count)s %(info.format_id)s %(progress.speed)s %(progress.eta)s";
const PRINT_FORMATS: &str = "before_dl:CCFMT %(format_id)s";
const PRINT_FILE: &str = "after_move:CCFILE %(filepath)s";

/// The first run on a Mac can be slow: macOS checks the files yt-dlp unpacks (DESIGN.md).
pub const INFO_TIMEOUT: Duration = Duration::from_secs(180);
const VERSION_TIMEOUT: Duration = Duration::from_secs(30);
const UPDATE_TIMEOUT: Duration = Duration::from_secs(120);
/// Downloads have no total limit, but give up if yt-dlp prints nothing for this long.
const DOWNLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_INFO_JSON: usize = 8 * 1024 * 1024;
const MAX_SMALL_OUTPUT: usize = 1024 * 1024;

fn os(v: &[&str]) -> Vec<OsString> {
    v.iter().map(OsString::from).collect()
}

/// Options for every yt-dlp run: no user/system config, no plugins, no
/// cookies, no cache, no playlist expansion, no `--exec`, plain output.
pub(crate) fn common_args() -> Vec<OsString> {
    os(&[
        "--ignore-config", // alias --no-config
        "--no-plugin-dirs",
        "--no-playlist",
        "--no-exec",
        "--no-batch-file",
        "--no-cookies",
        "--no-cookies-from-browser",
        "--no-cache-dir",
        "--restrict-filenames",
        "--color",
        "never",
        "--encoding",
        "utf-8",
    ])
}

/// `--no-js-runtimes --js-runtimes deno:<absolute path>` when a bundled deno
/// is given, so yt-dlp uses exactly that one. Without it yt-dlp falls back to
/// its default (a `deno` on PATH, if any).
pub(crate) fn js_runtime_args(deno: Option<&Path>) -> Vec<OsString> {
    let Some(deno) = deno else { return Vec::new() };
    let abs = std::path::absolute(deno).unwrap_or_else(|_| deno.to_path_buf());
    let mut spec = OsString::from("deno:");
    spec.push(abs.as_os_str());
    vec!["--no-js-runtimes".into(), "--js-runtimes".into(), spec]
}

/// `ffmpeg`: the bundled ffmpeg, so yt-dlp sees the same tools as for the download (and does
/// not warn "ffmpeg not found" or pick its default formats as if it could not merge).
pub(crate) fn info_args(
    url: &VideoUrl,
    ffmpeg: Option<&Path>,
    deno: Option<&Path>,
) -> Vec<OsString> {
    let mut a = common_args();
    a.extend(js_runtime_args(deno));
    if let Some(ffmpeg) = ffmpeg {
        a.push("--ffmpeg-location".into());
        a.push(ffmpeg.as_os_str().to_owned());
    }
    // -v: yt-dlp's steps ("Downloading webpage", "Solving JS challenges") reach the log.
    a.extend(os(&["-v", "--dump-single-json", "--skip-download", "--"]));
    a.push(url.canonical().into());
    a
}

/// What a download starts from.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Input<'a> {
    /// Extract the video page again (`-- <canonical URL>`).
    Url(&'a VideoUrl),
    /// yt-dlp's info JSON from the lookup (`--load-info-json <file>`): no new page
    /// extraction; `-f` still selects the formats from the JSON's format list. The file is
    /// an absolute path this app wrote into its private work folder.
    InfoJson(&'a Path),
}

pub(crate) fn download_args(
    ffmpeg: &Path,
    deno: Option<&Path>,
    input: Input,
    work_dir: &Path,
) -> Vec<OsString> {
    let mut a = common_args();
    a.extend(js_runtime_args(deno));
    a.extend(os(&[
        "-f",
        FORMAT,
        "--merge-output-format",
        "mp4",
        "--remux-video",
        "mp4",
        "--ffmpeg-location",
    ]));
    a.push(ffmpeg.as_os_str().to_owned());
    // The work folder goes in --paths (not templated, so `%` in a user path is
    // harmless); the file name comes only from the id.
    a.push("--paths".into());
    a.push(work_dir.as_os_str().to_owned());
    a.extend(os(&[
        "--output",
        "%(id)s.%(ext)s",
        // Verbose: yt-dlp's steps (also those --print would otherwise silence) reach the log.
        "-v",
        "--no-mtime",
        "--no-simulate",
        "--newline",
        "--progress",
        "--progress-template",
        PROGRESS_TEMPLATE,
        "--print",
        PRINT_FORMATS,
        "--print",
        PRINT_FILE,
    ]));
    match input {
        Input::Url(url) => {
            a.push("--".into());
            a.push(url.canonical().into());
        }
        Input::InfoJson(file) => {
            // The value goes right after the flag, so it is never read as an option (and it is
            // absolute, so it never starts with `-` either).
            debug_assert!(file.is_absolute());
            a.push("--load-info-json".into());
            a.push(file.as_os_str().to_owned());
        }
    }
    a
}

// ---------------------------------------------------------------------------
// Error mapping
// ---------------------------------------------------------------------------

/// The message for YouTube's "Sign in to confirm you're not a bot".
pub const BOT_CHECK: &str = "YouTube asked to confirm you're not a bot. This usually passes \
after a few minutes; wait and try again. Updating yt-dlp can also help.";

/// The download from the saved info JSON failed in a way that a fresh look at the video page
/// can fix: the stream links in it expired or were refused.
pub(crate) fn stale_info_failure(stderr: &str) -> bool {
    [
        "HTTP Error 403",
        "HTTP Error 404",
        "HTTP Error 410",
        "unable to download video data",
        "Requested format is not available",
    ]
    .iter()
    .any(|n| stderr.contains(n))
}

/// Turn yt-dlp's stderr into a user-facing error.
pub(crate) fn map_error(stderr: &str) -> DlError {
    let has = |needles: &[&str]| needles.iter().any(|n| stderr.contains(n));
    let unavailable = |m: &str| DlError::Unavailable(m.to_string());
    if has(&["Private video", "This video is private"]) {
        return unavailable("this video is private.");
    }
    if has(&[
        "Sign in to confirm your age",
        "age-restricted",
        "inappropriate for some users",
    ]) {
        return unavailable("this video is age-restricted and needs a signed-in account, which ClipCutter does not use.");
    }
    if has(&["This live event", "Premieres in", "will begin in"]) {
        return unavailable("this is a live event or premiere that has not started yet.");
    }
    if has(&["members-only", "members only", "Join this channel"]) {
        return unavailable("this video is for channel members only.");
    }
    if has(&[
        "not available in your country",
        "not made this video available in your country",
        "geo restrict",
    ]) {
        return unavailable("this video is not available in your country.");
    }
    if has(&[
        "Video unavailable",
        "This video has been removed",
        "This video is no longer available",
        "This video is unavailable",
    ]) {
        return unavailable("the video was removed or is not available.");
    }
    if has(&["not a bot"]) {
        return DlError::Ytdlp(BOT_CHECK.into());
    }
    if has(&[
        "HTTP Error 403",
        "Requested format is not available",
        "Unable to extract",
        "nsig extraction failed",
    ]) {
        let mut msg = last_error_line(stderr);
        if !msg.ends_with(['.', '!', '?']) {
            msg.push('.');
        }
        return DlError::Ytdlp(format!("{msg} Updating yt-dlp often fixes this."));
    }
    DlError::Ytdlp(last_error_line(stderr))
}

fn last_error_line(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        // With -v, yt-dlp's own debug lines are never the reason it failed.
        .filter(|l| !l.is_empty() && !l.starts_with("[debug]"))
        .collect();
    let line = lines
        .iter()
        .rev()
        .find(|l| l.starts_with("ERROR:"))
        .or(lines.last())
        .copied()
        .unwrap_or("yt-dlp exited with an error");
    let mut msg = line.strip_prefix("ERROR:").unwrap_or(line).trim();
    // "[youtube] abcdefghijk: message" -> "message"
    if let Some(r) = msg.strip_prefix('[') {
        if let Some((_, after)) = r.split_once("] ") {
            msg = after.split_once(": ").map_or(after, |(_, m)| m);
        }
    }
    let msg: String = msg.chars().take(500).collect();
    if msg.is_empty() {
        "yt-dlp exited with an error".into()
    } else {
        msg
    }
}

/// A run that exited with an error: the mapped error, with yt-dlp's last stderr lines.
fn exit_error(done: &process::Finished) -> DlError {
    map_error(&done.stderr_tail).with_output(&done.stderr_tail)
}

/// One line yt-dlp printed, as an activity line: `[debug]` lines at level debug, `ERROR:` and
/// `WARNING:` lines at error and warn, `[jsc:deno]` lines from deno, `[download]` percentages
/// as progress lines.
pub(crate) fn ytdlp_line(line: &str) -> ActivityLine {
    let clean = activity::clean_text(line);
    let t = clean.as_str();
    let level = if t.starts_with("[debug]") {
        Level::Debug
    } else if t.starts_with("ERROR:") {
        Level::Error
    } else if t.starts_with("WARNING:") {
        Level::Warn
    } else {
        Level::Info
    };
    let source = if t.starts_with("[jsc:deno]") {
        Source::Deno
    } else {
        Source::YtDlp
    };
    ActivityLine {
        progress: t.starts_with("[download]") && t.contains('%'),
        ..ActivityLine::new(level, source, t)
    }
}

/// "exited with code 1 after 2.3 s" for the log.
fn exit_text(done: &process::Finished) -> String {
    let code = done
        .status
        .code()
        .map_or_else(|| "a signal".to_string(), |c| format!("code {c}"));
    format!(
        "yt-dlp exited with {code} after {}",
        activity::elapsed_text(done.elapsed)
    )
}

// ---------------------------------------------------------------------------
// Progress
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct ProgressLine {
    pub finished: bool,
    /// Fraction of this stream, if known.
    pub fraction: Option<f64>,
    pub format_id: String,
    pub downloaded: Option<u64>,
    /// Total size, or yt-dlp's estimate.
    pub total: Option<u64>,
    pub speed: Option<f64>,
    pub eta: Option<f64>,
}

fn num(s: &str) -> Option<f64> {
    s.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)
}

/// Parse one `CCPROG ...` line printed through `PROGRESS_TEMPLATE`.
pub(crate) fn parse_progress(line: &str) -> Option<ProgressLine> {
    let mut it = line.trim().split_ascii_whitespace();
    if it.next()? != "CCPROG" {
        return None;
    }
    let status = it.next()?;
    let downloaded = num(it.next()?);
    let total = num(it.next()?).filter(|v| *v > 0.0);
    let estimate = num(it.next()?).filter(|v| *v > 0.0);
    let frag_idx = num(it.next()?);
    let frag_count = num(it.next()?).filter(|v| *v > 0.0);
    let format_id = it.next().unwrap_or("NA").to_string();
    let speed = it.next().and_then(num);
    let eta = it.next().and_then(num);
    let finished = status == "finished";
    let fraction = if finished {
        Some(1.0)
    } else {
        match (downloaded, total.or(estimate), frag_idx, frag_count) {
            (Some(d), Some(t), _, _) => Some(d / t),
            (_, _, Some(i), Some(c)) => Some(i / c),
            _ => None,
        }
        .map(|f| f.clamp(0.0, 1.0))
    };
    Some(ProgressLine {
        finished,
        fraction,
        format_id,
        downloaded: downloaded.map(|d| d as u64),
        total: total.or(estimate).map(|t| t as u64),
        speed,
        eta,
    })
}

/// Number of streams from the `CCFMT <format_id>` line ("137+140" -> 2).
pub(crate) fn parse_format_count(line: &str) -> Option<usize> {
    let f = line.trim().strip_prefix("CCFMT ")?.trim();
    if f.is_empty() || f == "NA" {
        return None;
    }
    Some(f.split('+').count())
}

/// Combines per-stream progress (video, then audio) into one fraction.
#[derive(Debug, Default)]
pub(crate) struct ProgressTracker {
    streams: usize,
    done: usize,
    current: Option<String>,
    current_fraction: f64,
    last: f32,
}

impl ProgressTracker {
    /// Weight of stream `i` of `n`: with a separate video and audio stream the
    /// video is most of the bytes, so it gets 90 %.
    fn weight(i: usize, n: usize) -> f64 {
        match n {
            0 | 1 => 1.0,
            2 => [0.9, 0.1][i.min(1)],
            n => 1.0 / n as f64,
        }
    }

    pub fn set_streams(&mut self, n: usize) {
        self.streams = n.max(1);
    }

    /// The stream being downloaded (1-based) and the number of streams.
    pub fn position(&self) -> (usize, usize) {
        let n = self.streams.max(self.done + 1);
        ((self.done + 1).min(n), n)
    }

    /// Feed a parsed line; returns the new overall fraction when it moved forward.
    pub fn update(&mut self, p: &ProgressLine) -> Option<f32> {
        if self.current.as_deref() != Some(p.format_id.as_str()) {
            if self.current.is_some() && self.current_fraction > 0.0 {
                self.done += 1;
            }
            self.current = Some(p.format_id.clone());
            self.current_fraction = 0.0;
        }
        if let Some(f) = p.fraction {
            self.current_fraction = self.current_fraction.max(f);
        }
        let n = self.streams.max(self.done + 1);
        let mut total: f64 = (0..self.done.min(n)).map(|i| Self::weight(i, n)).sum();
        total += Self::weight(self.done, n) * self.current_fraction;
        // 1.0 is reported only once the merged file is in place.
        let frac = (total.clamp(0.0, 0.99)) as f32;
        if frac > self.last {
            self.last = frac;
            Some(frac)
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Running yt-dlp
// ---------------------------------------------------------------------------

/// `tmp`: the folder yt-dlp (and the deno and ffmpeg it starts) use as their
/// temp folder; see [`TempRedirect`].
fn ytdlp_command(ytdlp: &Path, args: &[OsString], tmp: Option<&Path>) -> std::process::Command {
    let mut cmd = process::command(ytdlp);
    cmd.args(args);
    if let Some(tmp) = tmp {
        process::set_temp_dir(&mut cmd, tmp);
    }
    cmd
}

/// A private temp folder for one yt-dlp run, removed afterwards.
///
/// The PyInstaller builds of yt-dlp unpack themselves into `_MEI*` /
/// `_MEIxxxx` folders under the temp folder and remove them on exit; when yt-dlp
/// is killed (cancel, timeout) that folder is left behind. With TEMP / TMP /
/// TMPDIR pointing here the leftovers are deleted with this folder. Children
/// of yt-dlp (deno, ffmpeg) inherit the variables.
struct TempRedirect {
    path: Option<PathBuf>,
    /// Owned folder (fetch_info, run_simple); `None` for a subfolder of a
    /// caller's work folder.
    _owned: Option<tempfile::TempDir>,
}

impl TempRedirect {
    /// A fresh private folder in the OS temp folder. Falls back to no
    /// redirect if it cannot be created.
    fn new() -> Self {
        match tempfile::Builder::new()
            .prefix("clipcutter-ytdlp-")
            .rand_bytes(12)
            .tempdir()
        {
            Ok(d) => Self {
                path: Some(d.path().to_path_buf()),
                _owned: Some(d),
            },
            Err(_) => Self {
                path: None,
                _owned: None,
            },
        }
    }

    /// `<work>/.tmp`, inside the caller's private work folder.
    fn in_work(work: &Path) -> Self {
        let p = work.join(YTDLP_TMP_DIR);
        let path = std::fs::create_dir_all(&p).ok().map(|_| p);
        Self { path, _owned: None }
    }

    fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

impl Drop for TempRedirect {
    fn drop(&mut self) {
        if let Some(p) = &self.path {
            remove_dir_retry(p);
        }
    }
}

/// Name of yt-dlp's temp folder inside the download work folder.
pub(crate) const YTDLP_TMP_DIR: &str = ".tmp";

/// Attempts for removing a file or folder: on Windows, files of a process that
/// was just killed (taskkill) can stay locked for a moment while its handles
/// close. Elsewhere a failed delete does not heal by waiting.
const REMOVE_ATTEMPTS: u32 = if cfg!(windows) { 5 } else { 1 };
const REMOVE_RETRY_DELAY: Duration = Duration::from_millis(200);

/// Run `op` up to `attempts` times, sleeping `delay` between failures.
/// "Not found" counts as success (already removed).
pub(crate) fn retry_remove(
    attempts: u32,
    delay: Duration,
    mut op: impl FnMut() -> std::io::Result<()>,
) -> std::io::Result<()> {
    let mut i = 1;
    loop {
        match op() {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) if i >= attempts => return Err(e),
            Err(_) => {
                i += 1;
                std::thread::sleep(delay);
            }
        }
    }
}

/// Remove a folder and everything in it, retrying briefly on Windows (up to
/// 5 × 200 ms) while a just-killed process's files are still locked. A missing
/// folder is not an error. Meant for work and temp folders after a cancel.
pub fn remove_dir_all_retry(p: &Path) -> std::io::Result<()> {
    retry_remove(REMOVE_ATTEMPTS, REMOVE_RETRY_DELAY, || {
        std::fs::remove_dir_all(p)
    })
}

/// Remove a file, retrying like [`remove_dir_all_retry`].
pub fn remove_file_retry(p: &Path) -> std::io::Result<()> {
    retry_remove(REMOVE_ATTEMPTS, REMOVE_RETRY_DELAY, || {
        std::fs::remove_file(p)
    })
}

fn remove_dir_retry(p: &Path) {
    let _ = remove_dir_all_retry(p);
}

fn no_cancel() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

/// What the info lookup found: the parsed fields, and yt-dlp's whole JSON (for
/// [`InfoCache`], so the download does not ask YouTube again).
#[derive(Debug, Clone, PartialEq)]
pub struct FetchedInfo {
    pub info: VideoInfo,
    pub json: String,
}

/// Read id, title, duration and thumbnail, and keep yt-dlp's whole JSON. `ffmpeg` is the
/// bundled ffmpeg (as for the download); `deno` is the bundled JavaScript runtime yt-dlp
/// needs for full YouTube support (pass `None` if not bundled).
/// yt-dlp runs with `-v`; what it prints on stderr goes to `activity` as it runs.
pub fn fetch_info(
    ytdlp: &Path,
    ffmpeg: Option<&Path>,
    deno: Option<&Path>,
    url: &VideoUrl,
    cancel: &Arc<AtomicBool>,
    activity: Sink,
) -> Result<FetchedInfo, DlError> {
    let mut feed = Feed::new(activity);
    feed.app(format!(
        "Getting the video info for {} with yt-dlp (gives up after {} s)",
        url.canonical(),
        INFO_TIMEOUT.as_secs()
    ));
    let tmp = TempRedirect::new();
    let cmd = ytdlp_command(ytdlp, &info_args(url, ffmpeg, deno), tmp.path());
    let limits = Limits {
        timeout: Some(INFO_TIMEOUT),
        idle_timeout: None,
        max_stdout: MAX_INFO_JSON,
        step: "getting the video info",
    };
    let mut json = String::new();
    let done = process::run(cmd, limits, cancel, &mut |s, line| {
        if s == Stream::Stdout {
            json.push_str(line);
            json.push('\n');
        } else {
            feed.push(ytdlp_line(line));
        }
    })?;
    if !done.status.success() {
        feed.push(ActivityLine::new(
            Level::Warn,
            Source::App,
            exit_text(&done),
        ));
        return Err(exit_error(&done));
    }
    feed.app(format!(
        "yt-dlp answered in {}",
        activity::elapsed_text(done.elapsed)
    ));
    let info = parse_info(&json, url)?;
    Ok(FetchedInfo { info, json })
}

pub(crate) fn parse_info(json: &str, url: &VideoUrl) -> Result<VideoInfo, DlError> {
    #[derive(serde::Deserialize)]
    struct Raw {
        id: Option<String>,
        title: Option<String>,
        duration: Option<f64>,
        thumbnail: Option<String>,
        is_live: Option<bool>,
        live_status: Option<String>,
        #[serde(rename = "_type")]
        kind: Option<String>,
    }
    let raw: Raw = serde_json::from_str(json.trim())
        .map_err(|e| DlError::Ytdlp(format!("could not read video info: {e}")))?;
    if raw.kind.as_deref().is_some_and(|k| k != "video") {
        return Err(DlError::Unavailable(
            "the link did not resolve to a single video.".into(),
        ));
    }
    if raw.is_live == Some(true)
        || matches!(raw.live_status.as_deref(), Some("is_live" | "is_upcoming"))
    {
        return Err(DlError::Unavailable(
            "live streams can be cut only after they have ended.".into(),
        ));
    }
    let id = raw.id.unwrap_or_default();
    if id != url.id {
        return Err(DlError::Ytdlp(format!(
            "yt-dlp returned a different video ({id})"
        )));
    }
    let title = raw
        .title
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| id.clone());
    let duration = raw.duration.and_then(duration_from_json);
    let thumbnail = raw.thumbnail.filter(|t| t.starts_with("https://"));
    Ok(VideoInfo {
        id,
        title,
        duration,
        thumbnail,
    })
}

/// Longest duration taken from yt-dlp's JSON (about 31 years). Anything
/// larger, zero, negative or not finite is treated as unknown (yt-dlp
/// reports 0 for some videos whose length it could not read); this also keeps
/// `Duration::from_secs_f64` from panicking on values such as 1e20.
const MAX_DURATION_SECS: f64 = 1.0e9;

pub(crate) fn duration_from_json(secs: f64) -> Option<Duration> {
    (secs.is_finite() && secs > 0.0 && secs < MAX_DURATION_SECS)
        .then(|| Duration::from_secs_f64(secs))
}

/// Name of the info JSON copy inside the download work folder.
pub(crate) const INFO_JSON_FILE: &str = ".info.json";

/// Download into `work_dir` (must exist, private). Returns the merged mp4 path.
/// `deno`: see [`fetch_info`]. yt-dlp's lines go to `activity` (progress at most every 2 s).
///
/// `info_json`: yt-dlp's JSON from [`fetch_info`] for this video (from [`InfoCache`]). With
/// it, yt-dlp downloads with `--load-info-json` and does not extract the video page again.
/// If that fails because the stream links in it no longer work, the download is tried once
/// more from the URL, and the log says why.
// Each argument is a different input of the one yt-dlp run; a struct would only rename them.
#[allow(clippy::too_many_arguments)]
pub fn download(
    ytdlp: &Path,
    ffmpeg: &Path,
    deno: Option<&Path>,
    url: &VideoUrl,
    info_json: Option<&str>,
    work_dir: &Path,
    cancel: &Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(DlProgress),
    activity: Sink,
) -> Result<PathBuf, DlError> {
    let work = work_dir
        .canonicalize()
        .map_err(|e| DlError::Io(format!("work folder {}: {e}", work_dir.display())))?;
    if !work.is_dir() {
        return Err(DlError::Io(format!(
            "work folder {} is not a folder",
            work.display()
        )));
    }
    let mut feed = Feed::new(activity);
    let saved = match info_json {
        Some(json) => match write_private(&work.join(INFO_JSON_FILE), json) {
            Ok(p) => Some(p),
            Err(e) => {
                feed.push(ActivityLine::new(
                    Level::Warn,
                    Source::App,
                    format!("Could not use the saved video info ({e}); downloading from the link"),
                ));
                None
            }
        },
        None => None,
    };
    let Some(file) = saved else {
        feed.app(format!("Downloading {} with yt-dlp", url.canonical()));
        return run_download(
            ytdlp,
            ffmpeg,
            deno,
            Input::Url(url),
            url,
            &work,
            cancel,
            on_progress,
            &mut feed,
        );
    };
    feed.app(format!(
        "Downloading {} with yt-dlp, from the video info already fetched (no new look-up)",
        url.canonical()
    ));
    let first = run_download(
        ytdlp,
        ffmpeg,
        deno,
        Input::InfoJson(&file),
        url,
        &work,
        cancel,
        on_progress,
        &mut feed,
    );
    let _ = remove_file_retry(&file);
    match first {
        Err(e) if e.output().is_some_and(stale_info_failure) => {
            feed.push(ActivityLine::new(
                Level::Warn,
                Source::App,
                format!(
                    "The download from the saved video info failed ({}); the stream links in it \
                     may have expired. Trying once more from the link.",
                    e.base()
                ),
            ));
            run_download(
                ytdlp,
                ffmpeg,
                deno,
                Input::Url(url),
                url,
                &work,
                cancel,
                on_progress,
                &mut feed,
            )
        }
        r => r,
    }
}

/// Write `text` to a new file at `p` that only this user can read (0600 on unix), replacing
/// an older file of ours at that path. Returns `p`.
pub(crate) fn write_private(p: &Path, text: &str) -> std::io::Result<PathBuf> {
    use std::io::Write;
    if text.len() > MAX_INFO_JSON {
        return Err(std::io::Error::other("the video info is too large"));
    }
    let _ = remove_file_retry(p);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut f = o.open(p)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    Ok(p.to_path_buf())
}

/// One yt-dlp download run into `work` (canonical, existing).
#[allow(clippy::too_many_arguments)]
fn run_download(
    ytdlp: &Path,
    ffmpeg: &Path,
    deno: Option<&Path>,
    input: Input,
    url: &VideoUrl,
    work: &Path,
    cancel: &Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(DlProgress),
    feed: &mut Feed,
) -> Result<PathBuf, DlError> {
    let tmp = TempRedirect::in_work(work);
    let cmd = ytdlp_command(ytdlp, &download_args(ffmpeg, deno, input, work), tmp.path());
    let limits = Limits {
        timeout: None,
        idle_timeout: Some(DOWNLOAD_IDLE_TIMEOUT),
        max_stdout: MAX_SMALL_OUTPUT,
        step: "downloading the video",
    };
    let mut tracker = ProgressTracker::default();
    // Our format selector normally picks video + audio. The real count comes
    // from the CCFMT line on stdout, which can race the progress on stderr.
    tracker.set_streams(2);
    let mut reported: Option<PathBuf> = None;
    let mut last = DlProgress::default();
    let result = process::run(cmd, limits, cancel, &mut |_, line| {
        if let Some(p) = parse_progress(line) {
            let moved = tracker.update(&p);
            let (stream, streams) = tracker.position();
            last = DlProgress {
                fraction: moved.unwrap_or(last.fraction),
                stream,
                streams,
                downloaded_bytes: p.downloaded,
                total_bytes: p.total,
                speed_bps: p.speed,
                eta_secs: p.eta,
                merging: false,
            };
            feed.push(ActivityLine::progress(Source::YtDlp, last.describe()));
            if moved.is_some() {
                on_progress(last);
            }
        } else if let Some(n) = parse_format_count(line) {
            tracker.set_streams(n);
            let f = line.trim().trim_start_matches("CCFMT ").trim();
            feed.push(ActivityLine::new(
                Level::Info,
                Source::YtDlp,
                format!("[info] Downloading format {f}"),
            ));
        } else if let Some(path) = line.strip_prefix("CCFILE ") {
            reported = Some(PathBuf::from(path.trim()));
        } else {
            if line.trim_start().starts_with("[Merger]") {
                // The stream's bytes, speed and time left no longer apply while merging.
                last = DlProgress {
                    merging: true,
                    downloaded_bytes: None,
                    total_bytes: None,
                    speed_bps: None,
                    eta_secs: None,
                    ..last
                };
                on_progress(last);
            }
            feed.push(ytdlp_line(line));
        }
    });
    drop(tmp);
    let done = match result {
        Ok(d) => d,
        Err(e) => {
            remove_partials(work, &url.id);
            return Err(e);
        }
    };
    if !done.status.success() {
        remove_partials(work, &url.id);
        feed.push(ActivityLine::new(
            Level::Warn,
            Source::App,
            exit_text(&done),
        ));
        return Err(exit_error(&done));
    }
    feed.app(format!(
        "Download finished in {}",
        activity::elapsed_text(done.elapsed)
    ));
    let expected = work.join(format!("{}.mp4", url.id));
    let candidates = reported.into_iter().chain(std::iter::once(expected));
    for c in candidates {
        if let Some(p) = checked_output(work, &c) {
            // Keeps the last step: after a merge it stays "Merging ..." rather than going
            // back to "Downloading audio (2 of 2)".
            on_progress(DlProgress {
                fraction: 1.0,
                ..last
            });
            return Ok(p);
        }
    }
    Err(DlError::Ytdlp(
        "yt-dlp finished but the downloaded file was not found in the work folder.".into(),
    ))
}

/// `path` canonicalized, if it is a regular mp4 file directly inside `work`.
fn checked_output(work: &Path, path: &Path) -> Option<PathBuf> {
    let p = path.canonicalize().ok()?;
    let ok = p.parent() == Some(work)
        && p.is_file()
        && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4"));
    ok.then_some(p)
}

/// Remove what yt-dlp left for this id (`<id>.f137.mp4.part`, `<id>.temp.mp4`, ...).
fn remove_partials(work: &Path, id: &str) {
    let Ok(entries) = std::fs::read_dir(work) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with(id) && e.file_type().is_ok_and(|t| t.is_file() || t.is_symlink()) {
            let _ = remove_file_retry(&e.path());
        }
    }
}

/// Run a short yt-dlp command (no URL); returns all output lines if it succeeded. Every
/// line also goes to `feed`, if given.
fn run_simple(
    ytdlp: &Path,
    args: &[&str],
    timeout: Duration,
    step: &'static str,
    mut feed: Option<&mut Feed>,
) -> Result<String, DlError> {
    let tmp = TempRedirect::new();
    let cmd = ytdlp_command(ytdlp, &os(args), tmp.path());
    let limits = Limits {
        timeout: Some(timeout),
        idle_timeout: None,
        max_stdout: MAX_SMALL_OUTPUT,
        step,
    };
    let mut out = String::new();
    let done = process::run(cmd, limits, &no_cancel(), &mut |_, line| {
        out.push_str(line);
        out.push('\n');
        if let Some(f) = feed.as_deref_mut() {
            f.push(ytdlp_line(line));
        }
    })?;
    if !done.status.success() {
        if let Some(f) = feed {
            f.push(ActivityLine::new(
                Level::Warn,
                Source::App,
                exit_text(&done),
            ));
        }
        return Err(exit_error(&done));
    }
    Ok(out)
}

/// What a `--version` check of a bundled tool found.
#[derive(Debug, Clone, PartialEq)]
pub struct VersionCheck {
    /// The first line the tool printed, or why it failed.
    pub result: Result<String, String>,
    /// How long the tool took to answer.
    pub elapsed: Duration,
}

/// Run `program arg` (e.g. `ffmpeg -version`, `deno --version`) once, with the same process
/// handling as yt-dlp (no shell, own temp folder, whole process tree killed on timeout), and
/// time it. For the diagnostics report.
pub fn version_check(program: &Path, arg: &str, timeout: Duration) -> VersionCheck {
    run_check(program, &os(&[arg]), timeout, "printing its version")
}

/// Run `program args` once (no shell, own temp folder, process tree killed on timeout) and
/// return the first line it printed on stdout, or why it failed, with the time it took.
pub fn run_check(
    program: &Path,
    args: &[OsString],
    timeout: Duration,
    step: &'static str,
) -> VersionCheck {
    let started = std::time::Instant::now();
    let tmp = TempRedirect::new();
    let cmd = ytdlp_command(program, args, tmp.path());
    let limits = Limits {
        timeout: Some(timeout),
        idle_timeout: None,
        max_stdout: MAX_SMALL_OUTPUT,
        step,
    };
    let mut first: Option<String> = None;
    let r = process::run(cmd, limits, &no_cancel(), &mut |s, line| {
        if s == Stream::Stdout && first.is_none() && !line.trim().is_empty() {
            first = Some(activity::clean_text(line));
        }
    });
    let result = match r {
        Ok(done) if done.status.success() => first.ok_or_else(|| "printed nothing".to_string()),
        Ok(done) => {
            let tail = activity::tail_lines(&done.stderr_tail, 3).replace('\n', " | ");
            Err(format!(
                "{}; {tail}",
                exit_text(&done).replacen("yt-dlp ", "", 1)
            ))
        }
        Err(e) => Err(match e.output() {
            Some(o) => format!("{e} {}", o.replace('\n', " | ")),
            None => e.to_string(),
        }),
    };
    VersionCheck {
        result,
        elapsed: started.elapsed(),
    }
}

/// `yt-dlp --version`. Remembered for the rest of the process per binary
/// (path, size and modification time), so the startup checks, the app's
/// version display and later calls run the binary only once.
pub fn ytdlp_version(ytdlp: &Path) -> Result<String, DlError> {
    if let Some(v) = known_version(ytdlp) {
        return Ok(v);
    }
    read_ytdlp_version(ytdlp)
}

/// Always runs the binary, and remembers the answer.
fn read_ytdlp_version(ytdlp: &Path) -> Result<String, DlError> {
    let out = run_simple(
        ytdlp,
        &["--ignore-config", "--version"],
        VERSION_TIMEOUT,
        "printing its version",
        None,
    )?;
    let v = out
        .lines()
        .map(str::trim)
        .find(|l| looks_like_version(l))
        .map(str::to_string)
        .ok_or_else(|| DlError::Ytdlp("could not read the yt-dlp version".into()))?;
    remember_version(ytdlp, &v);
    Ok(v)
}

/// Identifies one build of a binary file: size and modification time.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified_nanos: u128,
}

impl FileStamp {
    fn of(p: &Path) -> Option<Self> {
        let m = std::fs::metadata(p).ok()?;
        let modified_nanos = m
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_nanos();
        Some(Self {
            len: m.len(),
            modified_nanos,
        })
    }
}

type VersionMemo = std::collections::HashMap<PathBuf, (FileStamp, String)>;

fn version_memo() -> std::sync::MutexGuard<'static, VersionMemo> {
    static MEMO: std::sync::OnceLock<std::sync::Mutex<VersionMemo>> = std::sync::OnceLock::new();
    MEMO.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn known_version(p: &Path) -> Option<String> {
    let stamp = FileStamp::of(p)?;
    match version_memo().get(p) {
        Some((s, v)) if *s == stamp => Some(v.clone()),
        _ => None,
    }
}

fn remember_version(p: &Path, v: &str) {
    if let Some(stamp) = FileStamp::of(p) {
        version_memo().insert(p.to_path_buf(), (stamp, v.to_string()));
    }
}

fn forget_version(p: &Path) {
    version_memo().remove(p);
}

/// File next to the updatable copy that records the bundled binary's version
/// with its size and modification time, so the bundled yt-dlp is run only
/// after it changed (an app update), not at every start.
const BUNDLED_STAMP: &str = ".bundled-yt-dlp-version";

fn read_bundled_stamp(file: &Path, bundled: &FileStamp) -> Option<String> {
    let text = std::fs::read_to_string(file).ok()?;
    let mut l = text.lines();
    let len: u64 = l.next()?.parse().ok()?;
    let modified_nanos: u128 = l.next()?.parse().ok()?;
    let v = l.next()?.trim();
    (FileStamp {
        len,
        modified_nanos,
    } == *bundled
        && looks_like_version(v))
    .then(|| v.to_string())
}

/// File next to the updatable copy recording which bundled binary it was copied from (its
/// size and modification time) and whether `yt-dlp -U` has updated the copy since.
pub(crate) const COPIED_FROM: &str = ".copied-from";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CopyRecord {
    /// The bundled binary the copy came from; `None` if unknown.
    pub from: Option<FileStamp>,
    /// The copy was updated with `yt-dlp -U` after it was copied.
    pub updated: bool,
}

impl CopyRecord {
    pub fn read(bin: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(bin.join(COPIED_FROM)).ok()?;
        let mut l = text.lines().map(str::trim);
        let len: u64 = l.next()?.parse().ok()?;
        let modified_nanos: u128 = l.next()?.parse().ok()?;
        let updated = match l.next()? {
            "updated" => true,
            "copied" => false,
            _ => return None,
        };
        let from = (len, modified_nanos) != (0, 0);
        Some(Self {
            from: from.then_some(FileStamp {
                len,
                modified_nanos,
            }),
            updated,
        })
    }

    pub fn write(&self, bin: &Path) -> std::io::Result<()> {
        let (len, nanos) = self
            .from
            .as_ref()
            .map_or((0, 0), |s| (s.len, s.modified_nanos));
        let state = if self.updated { "updated" } else { "copied" };
        std::fs::write(bin.join(COPIED_FROM), format!("{len}\n{nanos}\n{state}\n"))
    }
}

/// Version of the bundled yt-dlp, from the stamp file when it still matches.
fn bundled_version(bundled: &Path, stamp_file: &Path) -> Result<String, DlError> {
    let stamp = FileStamp::of(bundled);
    if let Some(v) = stamp
        .as_ref()
        .and_then(|s| read_bundled_stamp(stamp_file, s))
    {
        return Ok(v);
    }
    let v = ytdlp_version(bundled)?;
    if let Some(s) = stamp {
        let _ = std::fs::write(
            stamp_file,
            format!("{}\n{}\n{v}\n", s.len, s.modified_nanos),
        );
    }
    Ok(v)
}

/// yt-dlp versions look like `2026.12.12` or `2026.12.12.232415` (nightly).
fn looks_like_version(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    (3..=4).contains(&parts.len())
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn version_key(s: &str) -> Vec<u64> {
    s.split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

fn exe_name() -> &'static str {
    if cfg!(windows) {
        "yt-dlp.exe"
    } else {
        "yt-dlp"
    }
}

/// Ensure `<data_dir>/bin/yt-dlp[.exe]` exists (copied from `bundled` if missing) and return it.
///
/// The copy is replaced by the bundled binary when it is missing, does not
/// run, or is older than the bundled one (e.g. after an app update).
pub fn ensure_updatable_copy(bundled: &Path, data_dir: &Path) -> Result<PathBuf, DlError> {
    let bin = data_dir.join("bin");
    std::fs::create_dir_all(&bin).map_err(|e| DlError::Io(format!("{}: {e}", bin.display())))?;
    let copy = bin.join(exe_name());
    let stamp_file = bin.join(BUNDLED_STAMP);
    let bundled_stamp = FileStamp::of(bundled);
    // The app was updated and the copy is still the old bundled binary (never `yt-dlp -U`'d):
    // replace it without running it. A copy from an older build can be broken in a way that
    // makes it hang (build 4 on Intel Macs), and it is no newer than what it was copied from.
    // No record (copies made before records existed) counts as "the app changed".
    let record = CopyRecord::read(&bin);
    let stale = match &record {
        None => true,
        Some(r) => !r.updated && (r.from.is_none() || r.from != bundled_stamp),
    };
    // Every version read here is remembered (see `ytdlp_version`), so the app's
    // version display does not run yt-dlp again; the bundled binary's version is
    // also kept in a stamp file, so a normal start runs yt-dlp once (the copy).
    if copy.is_file() && !stale {
        if let Ok(have) = ytdlp_version(&copy) {
            match bundled_version(bundled, &stamp_file) {
                Ok(b) if version_key(&b) > version_key(&have) => {}
                // Copy is current, or the bundled one cannot tell us: keep the copy.
                _ => return Ok(copy),
            }
        }
    }
    // Write to a fresh, uniquely named file next to the target and rename it
    // over the target, so a half-written copy is never run and two callers can
    // not write the same temp file. The app also never runs this concurrently
    // with `update_ytdlp` (it holds its update lock).
    let mut tmp = tempfile::Builder::new()
        .prefix(&format!(".{}.", exe_name()))
        .suffix(".tmp")
        .tempfile_in(&bin)
        .map_err(|e| DlError::Io(format!("copy yt-dlp: {e}")))?;
    let mut src =
        std::fs::File::open(bundled).map_err(|e| DlError::Io(format!("copy yt-dlp: {e}")))?;
    std::io::copy(&mut src, tmp.as_file_mut())
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(|e| DlError::Io(format!("copy yt-dlp: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o755))
            .map_err(|e| DlError::Io(format!("chmod yt-dlp: {e}")))?;
    }
    // On error the temp file is removed when `tmp` is dropped. The returned
    // handle is closed right away so the file is not open for writing when run.
    drop(
        tmp.persist(&copy)
            .map_err(|e| DlError::Io(format!("install yt-dlp: {}", e.error)))?,
    );
    let _ = CopyRecord {
        from: bundled_stamp,
        updated: false,
    }
    .write(&bin);
    // The copy is the bundled binary: its version is the bundled one, if known.
    forget_version(&copy);
    if let Some(v) = FileStamp::of(bundled).and_then(|s| read_bundled_stamp(&stamp_file, &s)) {
        remember_version(&copy, &v);
    }
    Ok(copy)
}

/// Run `yt-dlp -v -U` on the updatable copy; returns the new version. Its whole output goes
/// to `activity` (not rate-limited), whether the update works or not.
pub fn update_ytdlp(ytdlp_copy: &Path, activity: Sink) -> Result<String, DlError> {
    // What the copy was before, to tell a real update from "yt-dlp is up to date".
    let before_stamp = FileStamp::of(ytdlp_copy);
    let before_version = ytdlp_version(ytdlp_copy).ok();
    let mut feed = Feed::unlimited(activity);
    feed.app(format!(
        "Updating yt-dlp (yt-dlp -U, gives up after {} s)",
        UPDATE_TIMEOUT.as_secs()
    ));
    let out = run_simple(
        ytdlp_copy,
        &[
            "--ignore-config",
            "--no-cache-dir",
            "--color",
            "never",
            "-v",
            "-U",
        ],
        UPDATE_TIMEOUT,
        "updating itself",
        Some(&mut feed),
    )?;
    // Trust what the binary now says (read again: the file may have been
    // replaced within the clock's resolution); fall back to the update message.
    forget_version(ytdlp_copy);
    let v = read_ytdlp_version(ytdlp_copy).or_else(|e| parse_update_output(&out).ok_or(e))?;
    // From now on the copy is kept across app updates while it is newer than the bundled one.
    // Only if `-U` really changed it: "yt-dlp is up to date" leaves the copy the bundled
    // binary, which an app update must still replace.
    let changed = before_version.as_deref() != Some(v.as_str())
        || before_stamp.is_none()
        || FileStamp::of(ytdlp_copy) != before_stamp;
    if let Some(bin) = ytdlp_copy.parent() {
        let record = CopyRecord::read(bin);
        let was_updated = record.as_ref().is_some_and(|r| r.updated);
        if changed && !was_updated {
            let _ = CopyRecord {
                from: record.and_then(|r| r.from),
                updated: true,
            }
            .write(bin);
        }
    }
    feed.app(format!("yt-dlp is now version {v}"));
    Ok(v)
}

/// The version from "Updated yt-dlp to stable@2026.12.12 from yt-dlp/yt-dlp"
/// or "yt-dlp is up to date (stable@2026.12.12 from yt-dlp/yt-dlp)".
pub(crate) fn parse_update_output(out: &str) -> Option<String> {
    out.lines()
        .filter(|l| l.contains("Updated yt-dlp to") || l.contains("is up to date"))
        .flat_map(|l| l.split(|c: char| c.is_whitespace() || matches!(c, '@' | '(' | ')')))
        .find(|t| looks_like_version(t))
        .map(str::to_string)
}

#[cfg(test)]
mod tests;
