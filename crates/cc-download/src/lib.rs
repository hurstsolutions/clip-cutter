//! YouTube URL validation and yt-dlp for ClipCutter. See docs/DESIGN.md.
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use cc_core::activity::{self, ActivityLine, Feed, Level, Sink, Source};

mod info_cache;
mod latest;
mod openpgp;
mod preview;
mod process;
mod store;
mod unzip;
mod update;

pub use cc_core::sections::Section;
pub use info_cache::{CachedInfo, InfoCache, INFO_DIR_PREFIX, INFO_MAX_AGE};
pub use latest::{
    is_newer, latest_ytdlp_version, parse_latest_release, CHECK_TIMEOUT, LATEST_RELEASE_URL,
    MAX_RESPONSE_BYTES,
};

pub use preview::{
    download_preview, PreviewFile, PreviewLimits, PreviewStore, PREVIEW_DIR_PREFIX, PREVIEW_FORMAT,
    PREVIEW_MAX_BYTES, PREVIEW_MAX_DURATION, PREVIEW_TOO_BIG, PREVIEW_TOO_LONG,
};
pub use store::{
    active_ytdlp, bundled_dir, ensure_updatable_copy, ensure_ytdlp, launcher_in, launcher_name,
    release_asset, store_root, use_bundled_ytdlp, ActiveYtdlp, Origin, RunFrom, BUNDLE_DIR,
    FIRST_RUN_TIMEOUT, STORE_DIR,
};
pub use update::{active_launcher, update_ytdlp, ASSET_HOSTS, MAX_ZIP_BYTES};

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
    /// The preview is not downloaded: the video is too long or the file too large.
    #[error("{0}")]
    TooBig(String),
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
    /// Downloading only parts of the video ([`download_sections`]): the part being downloaded
    /// (1-based) and how many there are; 0 for a whole-video download. Each part holds video
    /// and audio at once, so `stream` / `streams` do not apply then.
    pub part: usize,
    pub parts: usize,
}

impl DlProgress {
    /// The step in plain words: "Downloading video (1 of 2): 45 MB of 120 MB, 3.1 MB/s,
    /// about 25 s left", "Merging video and audio into one file".
    pub fn describe(&self) -> String {
        if self.merging {
            return "Merging video and audio into one file".into();
        }
        let what = match (self.stream.max(1), self.streams.max(1)) {
            _ if self.parts > 0 => format!(
                "Downloading part {} of {}",
                self.part.clamp(1, self.parts),
                self.parts
            ),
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
/// Section downloads: which section (its start, as yt-dlp prints it) went to which file.
const PRINT_PART: &str = "after_move:CCPART %(section_start)s %(filepath)s";
/// Section downloads run ffmpeg (yt-dlp's ffmpeg downloader, `-loglevel quiet`), which
/// prints no progress of its own; this asks it for `key=value` progress lines on stderr, which
/// yt-dlp passes through to us. Constant text: nothing from the user or the video.
/// `-loglevel error` (yt-dlp runs it with `quiet`): its reason for failing ("Server returned
/// 403 Forbidden") reaches the log and the error details.
///
/// `-copyts` keeps the video's own timestamps in each part, so the part's start time (its
/// first frame, the keyframe before the section) says exactly where it sits on the video's
/// timeline. Without it ffmpeg's mp4 muxer moves the first shown frame to zero, up to a frame
/// after the section start, and audio and video can be cut to different frame grids.
const SECTION_FFMPEG_ARGS: &str =
    "ffmpeg_o:-copyts -progress pipe:2 -stats_period 1 -loglevel error";
/// A section download refused with 403 is tried once more after this long (see
/// [`download_sections`]).
pub const SECTION_RETRY_DELAY: Duration = Duration::from_secs(5);

/// The first run on a Mac can be slow: macOS checks the files yt-dlp unpacks (DESIGN.md).
pub const INFO_TIMEOUT: Duration = Duration::from_secs(180);
const VERSION_TIMEOUT: Duration = Duration::from_secs(30);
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

/// `--download-sections` value for one section: `*<start>-<end>` in seconds with up to three
/// decimals, `inf` for a section that runs to the end of the video.
pub(crate) fn section_spec(s: &Section) -> String {
    let secs = |d: Duration| {
        let ms = d.as_millis();
        let mut t = format!("{}.{:03}", ms / 1000, ms % 1000);
        while t.ends_with('0') {
            t.pop();
        }
        t.trim_end_matches('.').to_string()
    };
    let end = if s.to_end {
        "inf".to_string()
    } else {
        secs(s.end)
    };
    format!("*{}-{end}", secs(s.start))
}

/// `sections`: download only these parts of the video, one file each (empty: the whole video).
pub(crate) fn download_args(
    ffmpeg: &Path,
    deno: Option<&Path>,
    input: Input,
    work_dir: &Path,
    sections: &[Section],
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
    let parts = !sections.is_empty();
    a.extend(os(&[
        "--output",
        // One file per section: `<id>.<section start>.mp4` (a number, from yt-dlp).
        if parts {
            "%(id)s.%(section_start)s.%(ext)s"
        } else {
            "%(id)s.%(ext)s"
        },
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
        if parts { PRINT_PART } else { PRINT_FILE },
    ]));
    for s in sections {
        a.push("--download-sections".into());
        a.push(section_spec(s).into());
    }
    if parts {
        a.extend(os(&["--downloader-args", SECTION_FFMPEG_ARGS]));
    }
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
after a few minutes; wait and try again. If an \"Update yt-dlp\" button shows at the bottom, \
updating can also help.";

/// The download from the saved info JSON failed in a way that a fresh look at the video page
/// can fix: the stream links in it expired or were refused.
pub(crate) fn stale_info_failure(stderr: &str) -> bool {
    [
        "HTTP Error 403",
        "HTTP Error 404",
        "HTTP Error 410",
        // The same from ffmpeg (section downloads).
        "Server returned 403 Forbidden",
        "Server returned 404 Not Found",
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
        return DlError::Ytdlp(format!(
            "{msg} If an \"Update yt-dlp\" button shows at the bottom, updating often fixes this."
        ));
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
    let mut files = download_any(
        ytdlp,
        ffmpeg,
        deno,
        url,
        info_json,
        &[],
        work_dir,
        cancel,
        on_progress,
        activity,
    )?;
    Ok(files.remove(0))
}

/// [`download`] of only `sections` of the video (yt-dlp `--download-sections`, which runs
/// ffmpeg on the stream links with `-ss <start> -t <length>` and copies the streams): one mp4
/// per section, returned in the order of `sections`.
///
/// The time 0 of each file is exactly the section's `start` on the video's timeline: ffmpeg
/// keeps the frames from the keyframe before the start as a pre-roll that an edit list hides
/// (negative timestamps), so a decoder still shows the exact frame at the start (measured,
/// DESIGN.md "Downloading only the selected parts"). Sections must not be empty.
///
/// YouTube sometimes refuses ffmpeg's first requests for new stream links (HTTP 403) and
/// serves the same links a few seconds later: a run refused that way is tried once more after
/// [`SECTION_RETRY_DELAY`] (as a whole-video download from the saved info, then once from
/// the URL if it is refused again).
#[allow(clippy::too_many_arguments)]
pub fn download_sections(
    ytdlp: &Path,
    ffmpeg: &Path,
    deno: Option<&Path>,
    url: &VideoUrl,
    info_json: Option<&str>,
    sections: &[Section],
    work_dir: &Path,
    cancel: &Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(DlProgress),
    activity: Sink,
) -> Result<Vec<PathBuf>, DlError> {
    if sections.is_empty() {
        return Err(DlError::Io("no parts of the video to download".into()));
    }
    download_any(
        ytdlp,
        ffmpeg,
        deno,
        url,
        info_json,
        sections,
        work_dir,
        cancel,
        on_progress,
        activity,
    )
}

/// What [`download`] and [`download_sections`] share: the info JSON, and the one retry from
/// the URL when its links have expired.
#[allow(clippy::too_many_arguments)]
fn download_any(
    ytdlp: &Path,
    ffmpeg: &Path,
    deno: Option<&Path>,
    url: &VideoUrl,
    info_json: Option<&str>,
    sections: &[Section],
    work_dir: &Path,
    cancel: &Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(DlProgress),
    activity: Sink,
) -> Result<Vec<PathBuf>, DlError> {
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
    let what = match sections.len() {
        0 => String::new(),
        1 => " (only the selected part)".to_string(),
        n => format!(" (only the {n} selected parts)"),
    };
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
    // One run; for sections, a run refused with 403 is tried once more after a short wait.
    let mut run = |input: Input, feed: &mut Feed| {
        let mut once = |feed: &mut Feed| {
            run_download(
                ytdlp,
                ffmpeg,
                deno,
                input,
                url,
                sections,
                &work,
                cancel,
                on_progress,
                feed,
            )
        };
        let r = once(feed);
        match r {
            Err(e) if !sections.is_empty() && e.output().is_some_and(stale_info_failure) => {
                feed.push(ActivityLine::new(
                    Level::Warn,
                    Source::App,
                    format!(
                        "YouTube refused the download of the parts ({}). Trying again in {} s.",
                        e.base(),
                        SECTION_RETRY_DELAY.as_secs()
                    ),
                ));
                if !wait_unless_cancelled(cancel, SECTION_RETRY_DELAY) {
                    return Err(DlError::Cancelled);
                }
                once(feed)
            }
            r => r,
        }
    };
    let Some(file) = saved else {
        feed.app(format!("Downloading {}{what} with yt-dlp", url.canonical()));
        return run(Input::Url(url), &mut feed);
    };
    feed.app(format!(
        "Downloading {}{what} with yt-dlp, from the video info already fetched (no new look-up)",
        url.canonical()
    ));
    let first = run(Input::InfoJson(&file), &mut feed);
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
            run(Input::Url(url), &mut feed)
        }
        r => r,
    }
}

/// Sleep for `d` in short steps; false if `cancel` was set meanwhile.
fn wait_unless_cancelled(cancel: &AtomicBool, d: Duration) -> bool {
    let until = std::time::Instant::now() + d;
    while std::time::Instant::now() < until {
        if cancel.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50).min(d));
    }
    !cancel.load(std::sync::atomic::Ordering::SeqCst)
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

/// One `key=value` progress line of the ffmpeg that yt-dlp runs for a section
/// ([`SECTION_FFMPEG_ARGS`]); these are not logged.
pub(crate) fn ffmpeg_progress_key(line: &str) -> Option<(&str, &str)> {
    let (k, v) = line.trim().split_once('=')?;
    let known = [
        "frame",
        "fps",
        "bitrate",
        "total_size",
        "out_time_us",
        "out_time_ms",
        "out_time",
        "dup_frames",
        "drop_frames",
        "speed",
        "progress",
    ];
    (known.contains(&k) || k.starts_with("stream_")).then_some((k, v.trim()))
}

/// Progress of a section download: parts in order, each weighted by its length; within a
/// part, ffmpeg's `out_time_us` against the part's length.
///
/// The part being downloaded is counted on ffmpeg's own stream (stderr): one `progress=end`
/// line ends each part. yt-dlp's `CCFMT` line before each part comes on stdout, which is read
/// separately, so it can be handled before or after ffmpeg's lines around it; it only names
/// the part in the log ([`announce`](Self::announce)) and never moves the progress.
#[derive(Debug, Default)]
pub(crate) struct PartsTracker {
    /// Length of each part, in microseconds (at least 1).
    lens: Vec<u64>,
    /// Parts ffmpeg has finished (`progress=end` lines seen).
    ended: usize,
    /// `CCFMT` lines seen (stdout).
    announced: usize,
    in_part_us: u64,
    /// Bytes written for the current part, and when (for the speed).
    bytes: Option<u64>,
    last_bytes: Option<(u64, std::time::Instant)>,
    speed: Option<f64>,
    /// Media seconds per second (ffmpeg's `speed=12.3x`).
    pace: Option<f64>,
    last: f32,
}

impl PartsTracker {
    pub fn new(sections: &[Section]) -> Self {
        let lens = sections
            .iter()
            .map(|s| {
                // A part that runs to the end is counted to the length yt-dlp reported (the
                // fraction stays below 1 until the files are in).
                let l = s.end.saturating_sub(s.start);
                u64::try_from(l.as_micros()).unwrap_or(u64::MAX).max(1)
            })
            .collect();
        Self {
            lens,
            ..Default::default()
        }
    }

    fn total(&self) -> u64 {
        self.lens
            .iter()
            .fold(0u64, |a, b| a.saturating_add(*b))
            .max(1)
    }

    /// The part ffmpeg's lines belong to now (0-based; the last one if yt-dlp ran more).
    fn current(&self) -> usize {
        self.ended.min(self.lens.len().saturating_sub(1))
    }

    /// Length of the parts already finished.
    fn done_us(&self) -> u64 {
        self.lens[..self.ended.min(self.lens.len())]
            .iter()
            .fold(0u64, |a, b| a.saturating_add(*b))
    }

    /// yt-dlp's `CCFMT` line before a part: returns that part's number (1-based, at most the
    /// number of parts), for the log.
    pub fn announce(&mut self) -> usize {
        self.announced += 1;
        self.announced.clamp(1, self.lens.len().max(1))
    }

    /// Feed an ffmpeg progress line; returns the new fraction when it moved forward.
    pub fn update(&mut self, key: &str, value: &str, now: std::time::Instant) -> Option<f32> {
        if self.lens.is_empty() {
            return None;
        }
        let len = self.lens[self.current()];
        match key {
            "out_time_us" => {
                let t = value.parse::<u64>().ok()?;
                self.in_part_us = t.min(len);
            }
            "progress" if value == "end" => {
                // This part is done; the next lines are the next part's.
                self.ended += 1;
                self.in_part_us = 0;
                self.bytes = None;
                self.last_bytes = None;
                self.speed = None;
            }
            "total_size" => {
                let b = value.parse::<u64>().ok()?;
                if let Some((b0, t0)) = self.last_bytes {
                    let dt = now.duration_since(t0).as_secs_f64();
                    if dt >= 0.5 && b >= b0 {
                        self.speed = Some((b - b0) as f64 / dt);
                        self.last_bytes = Some((b, now));
                    }
                } else {
                    self.last_bytes = Some((b, now));
                }
                self.bytes = Some(b);
                return None;
            }
            "speed" => {
                self.pace = value
                    .trim_end_matches('x')
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && *v > 0.0);
                return None;
            }
            _ => return None,
        }
        let done = self.done_us().saturating_add(self.in_part_us);
        let f = (done as f64 / self.total() as f64).clamp(0.0, 0.99) as f32;
        if f > self.last {
            self.last = f;
            Some(f)
        } else {
            None
        }
    }

    /// The progress to report now.
    pub fn progress(&self) -> DlProgress {
        let left_us = self
            .total()
            .saturating_sub(self.done_us().saturating_add(self.in_part_us));
        DlProgress {
            fraction: self.last,
            stream: 1,
            streams: 1,
            downloaded_bytes: self.bytes,
            total_bytes: None,
            speed_bps: self.speed,
            eta_secs: self.pace.map(|p| left_us as f64 / 1e6 / p),
            merging: false,
            part: self.current() + 1,
            parts: self.lens.len(),
        }
    }
}

/// `CCPART <section start> <path>`: (start in seconds, path).
pub(crate) fn parse_part_line(line: &str) -> Option<(f64, PathBuf)> {
    let rest = line.strip_prefix("CCPART ")?;
    let (start, path) = rest.split_once(' ')?;
    let start = start.trim().parse::<f64>().ok().filter(|v| v.is_finite())?;
    let path = path.trim();
    (!path.is_empty()).then(|| (start, PathBuf::from(path)))
}

/// One yt-dlp download run into `work` (canonical, existing). Returns the merged mp4 (one), or
/// with `sections` one file per section in their order.
#[allow(clippy::too_many_arguments)]
fn run_download(
    ytdlp: &Path,
    ffmpeg: &Path,
    deno: Option<&Path>,
    input: Input,
    url: &VideoUrl,
    sections: &[Section],
    work: &Path,
    cancel: &Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(DlProgress),
    feed: &mut Feed,
) -> Result<Vec<PathBuf>, DlError> {
    let tmp = TempRedirect::in_work(work);
    let cmd = ytdlp_command(
        ytdlp,
        &download_args(ffmpeg, deno, input, work, sections),
        tmp.path(),
    );
    let limits = Limits {
        timeout: None,
        idle_timeout: Some(DOWNLOAD_IDLE_TIMEOUT),
        max_stdout: MAX_SMALL_OUTPUT,
        step: "downloading the video",
    };
    let parts_mode = !sections.is_empty();
    let mut tracker = ProgressTracker::default();
    let mut parts = PartsTracker::new(sections);
    // Our format selector normally picks video + audio. The real count comes
    // from the CCFMT line on stdout, which can race the progress on stderr.
    tracker.set_streams(2);
    let mut reported: Option<PathBuf> = None;
    let mut reported_parts: Vec<(f64, PathBuf)> = Vec::new();
    let mut last = DlProgress::default();
    if parts_mode {
        last = parts.progress();
    }
    let result = process::run(cmd, limits, cancel, &mut |_, line| {
        if parts_mode {
            if let Some((k, v)) = ffmpeg_progress_key(line) {
                let moved = parts.update(k, v, std::time::Instant::now());
                last = parts.progress();
                if k == "out_time_us" {
                    feed.push(ActivityLine::progress(Source::YtDlp, last.describe()));
                }
                if moved.is_some() {
                    on_progress(last);
                }
                return;
            }
        }
        if let Some(p) = parse_progress(line) {
            if parts_mode {
                // ffmpeg's lines carry the progress of a part; yt-dlp's "finished" line only
                // repeats its size.
                let _ = p;
                return;
            }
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
                part: 0,
                parts: 0,
            };
            feed.push(ActivityLine::progress(Source::YtDlp, last.describe()));
            if moved.is_some() {
                on_progress(last);
            }
        } else if let Some(n) = parse_format_count(line) {
            tracker.set_streams(n);
            let f = line.trim().trim_start_matches("CCFMT ").trim();
            if parts_mode {
                // Only for the log: which part is ffmpeg's to count (see PartsTracker).
                let n = parts.announce();
                feed.push(ActivityLine::new(
                    Level::Info,
                    Source::YtDlp,
                    format!(
                        "[info] Downloading part {n} of {} ({}), format {f}",
                        sections.len(),
                        section_spec(&sections[n - 1]).trim_start_matches('*')
                    ),
                ));
                last = parts.progress();
                on_progress(last);
            } else {
                feed.push(ActivityLine::new(
                    Level::Info,
                    Source::YtDlp,
                    format!("[info] Downloading format {f}"),
                ));
            }
        } else if let Some(p) = parse_part_line(line) {
            reported_parts.push(p);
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
    if parts_mode {
        let mut files = Vec::with_capacity(sections.len());
        for (i, s) in sections.iter().enumerate() {
            let want = s.start.as_secs_f64();
            let found = reported_parts
                .iter()
                .find(|(start, _)| (start - want).abs() < 0.0015)
                .and_then(|(_, p)| checked_output(work, p));
            match found {
                Some(p) if !files.contains(&p) => files.push(p),
                _ => {
                    remove_partials(work, &url.id);
                    return Err(DlError::Ytdlp(format!(
                        "yt-dlp finished but part {} of {} ({}) was not found in the work folder.",
                        i + 1,
                        sections.len(),
                        section_spec(s).trim_start_matches('*')
                    )));
                }
            }
        }
        on_progress(DlProgress {
            fraction: 1.0,
            ..parts.progress()
        });
        return Ok(files);
    }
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
            return Ok(vec![p]);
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
    read_ytdlp_version(ytdlp, VERSION_TIMEOUT)
}

/// [`ytdlp_version`] with another time limit (the first run of a new version folder).
pub fn ytdlp_version_within(ytdlp: &Path, timeout: Duration) -> Result<String, DlError> {
    if let Some(v) = known_version(ytdlp) {
        return Ok(v);
    }
    read_ytdlp_version(ytdlp, timeout)
}

/// Always runs the binary, and remembers the answer.
fn read_ytdlp_version(ytdlp: &Path, timeout: Duration) -> Result<String, DlError> {
    let out = run_simple(
        ytdlp,
        &["--ignore-config", "--no-plugin-dirs", "--version"],
        timeout,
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
pub(crate) struct FileStamp {
    pub(crate) len: u64,
    pub(crate) modified_nanos: u128,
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

#[cfg(test)]
mod tests;
