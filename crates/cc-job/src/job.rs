//! Job request validation, the one-job-at-a-time slot, progress events and the
//! job runner state machine. The runner talks to the outside world only through
//! the [`Pipeline`] trait so it can be tested without yt-dlp or ffmpeg.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cc_core::activity::{ActivityLine, Level, Source};
use cc_core::sections::Section;
use cc_core::{
    ClipSource, CoreError, EditPlan, FfmpegJob, MediaInfo, OutputMode, TimeRange, Transitions,
};
use cc_download::{DlError, DlProgress, VideoInfo, VideoUrl};

use crate::disk::DISK_FULL_PREFIX;
use serde::{Deserialize, Serialize};

pub const MAX_URL_LEN: usize = 2048;
pub const MAX_RANGES_TEXT_LEN: usize = 20_000;
pub const MIN_DISSOLVE: f64 = 0.1;
pub const MAX_DISSOLVE: f64 = 5.0;
pub const DEFAULT_DISSOLVE: f64 = 1.0;

/// What the UI sends to `start_job` (see DESIGN.md).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRequest {
    pub url: String,
    pub ranges_text: String,
    pub mode: OutputMode,
    pub fade_in: bool,
    pub fade_out: bool,
    pub between: bool,
    pub dissolve_secs: f64,
    pub output_dir: String,
    /// Download only the parts of the video the ranges need (each padded by
    /// [`cc_core::sections::SECTION_PAD`]) instead of the whole video. Ignored without ranges
    /// or when the video's length is unknown. Off when missing.
    #[serde(default)]
    pub sections_only: bool,
}

/// A request that passed the checks that need no external tool.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckedRequest {
    pub url: String,
    pub ranges_text: String,
    pub mode: OutputMode,
    pub transitions: Transitions,
    pub output_dir: PathBuf,
    pub sections_only: bool,
}

/// Checks that need no yt-dlp/ffmpeg. URL allowlisting and range parsing are
/// done by cc-download / cc-core afterwards.
pub fn check_request(req: &JobRequest) -> Result<CheckedRequest, String> {
    let url = req.url.trim();
    if url.is_empty() {
        return Err("Enter a YouTube link.".into());
    }
    if url.len() > MAX_URL_LEN {
        return Err("The link is too long.".into());
    }
    if req.ranges_text.len() > MAX_RANGES_TEXT_LEN {
        return Err("The ranges text is too long.".into());
    }
    let between = req.between && req.mode == OutputMode::Joined;
    let uses_duration = req.fade_in || req.fade_out || between;
    let secs = if uses_duration {
        if !req.dissolve_secs.is_finite()
            || !(MIN_DISSOLVE..=MAX_DISSOLVE).contains(&req.dissolve_secs)
        {
            return Err(format!(
                "Dissolve length must be between {MIN_DISSOLVE} and {MAX_DISSOLVE} seconds."
            ));
        }
        req.dissolve_secs
    } else {
        DEFAULT_DISSOLVE
    };
    // Used exactly as given (security N4): no trimming, so the folder checked is the folder
    // written to.
    let out = req.output_dir.as_str();
    if out.is_empty() {
        return Err("Choose an output folder.".into());
    }
    let output_dir = PathBuf::from(out);
    if !output_dir.is_absolute() {
        return Err("The output folder must be a full path.".into());
    }
    Ok(CheckedRequest {
        url: url.to_string(),
        ranges_text: req.ranges_text.clone(),
        mode: req.mode,
        transitions: Transitions {
            fade_in: req.fade_in,
            fade_out: req.fade_out,
            between,
            duration: Duration::from_millis((secs * 1000.0).round() as u64),
        },
        output_dir,
        sections_only: req.sections_only,
    })
}

/// The plan checks that need only the video's length (`length`, yt-dlp's, which may be
/// rounded by up to [`cc_core::END_TOLERANCE`]), done leniently: the ranges are read against
/// the longest the video can be, and anything that cannot be decided without the file (range
/// errors, frame-exact dissolve math) is left to the checks after the download. So this fails
/// only where the downloaded video would fail too.
pub fn early_plan_check(req: &CheckedRequest, length: Duration) -> Result<(), JobError> {
    if length.is_zero() {
        return Ok(());
    }
    let longest = length + cc_core::END_TOLERANCE;
    let Ok(ranges) = cc_core::parse_ranges(&req.ranges_text, Some(longest)) else {
        return Ok(());
    };
    let media = MediaInfo {
        duration: longest,
        has_audio: true,
        width: 0,
        height: 0,
        // Unknown: the frame-exact checks wait for the download.
        fps: (0, 1),
        sar: (1, 1),
        full_range: false,
        start: Duration::ZERO,
    };
    cc_core::validate_plan(&make_plan(req, ranges), &media)?;
    Ok(())
}

pub fn make_plan(req: &CheckedRequest, ranges: Vec<TimeRange>) -> EditPlan {
    EditPlan {
        ranges,
        mode: req.mode,
        transitions: req.transitions,
    }
}

// ---------- check_ranges result ----------

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RangeSecs {
    pub start: f64,
    pub end: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RangesCheck {
    pub ok: bool,
    pub ranges: Vec<RangeSecs>,
    pub error: Option<String>,
}

pub fn ranges_check(result: Result<Vec<TimeRange>, CoreError>) -> RangesCheck {
    match result {
        Ok(r) => RangesCheck {
            ok: true,
            ranges: r
                .iter()
                .map(|t| RangeSecs {
                    start: t.start.as_secs_f64(),
                    end: t.end.as_secs_f64(),
                })
                .collect(),
            error: None,
        },
        Err(e) => RangesCheck {
            ok: false,
            ranges: vec![],
            error: Some(e.to_string()),
        },
    }
}

/// `durationSecs` from the UI: only a positive finite number is a known duration.
pub fn duration_from_secs(secs: f64) -> Option<Duration> {
    (secs.is_finite() && secs > 0.0 && secs < 1.0e9).then(|| Duration::from_secs_f64(secs))
}

// ---------- video_info result ----------

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoInfoDto {
    pub id: String,
    pub title: String,
    pub duration_secs: Option<f64>,
    pub thumbnail: Option<String>,
}

/// Only thumbnails the CSP allows (https://i.ytimg.com) are passed to the UI.
pub fn safe_thumbnail(url: Option<&str>) -> Option<String> {
    let u = url?;
    let rest = u.strip_prefix("https://i.ytimg.com/")?;
    if u.len() > 1024
        || rest
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '"' || c == '\\')
    {
        return None;
    }
    Some(u.to_string())
}

pub fn video_info_dto(v: &VideoInfo) -> VideoInfoDto {
    VideoInfoDto {
        id: v.id.clone(),
        title: v.title.clone(),
        duration_secs: v.duration.map(|d| d.as_secs_f64()),
        thumbnail: safe_thumbnail(v.thumbnail.as_deref()).or_else(|| {
            is_video_id(&v.id).then(|| format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", v.id))
        }),
    }
}

fn is_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

// ---------- progress events ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    Info,
    Download,
    Probe,
    Process,
    Done,
    Error,
    Cancelled,
}

impl Stage {
    pub fn is_final(self) -> bool {
        matches!(self, Stage::Done | Stage::Error | Stage::Cancelled)
    }
}

/// Payload of the `job-progress` event.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressEvent {
    pub job_id: u64,
    pub stage: Stage,
    pub percent: f64,
    pub clip: Option<u32>,
    pub clip_count: Option<u32>,
    pub message: String,
    pub outputs: Vec<String>,
    /// Final error events only: the raw tool output behind a short `message`, for a log or a
    /// "details" disclosure. Not sent when empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
    /// Download stage only, each when known: bytes of the stream being downloaded so far and
    /// in all, current speed (bytes per second) and the time left for that stream.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downloaded_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed_bps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eta_secs: Option<f64>,
}

/// Download covers 0..50 %.
pub fn download_percent(fraction: f32) -> f64 {
    f64::from(fraction.clamp(0.0, 1.0)) * 50.0
}

/// Processing covers 50..100 %, split evenly across clips. `index` is 0-based.
pub fn process_percent(index: usize, count: usize, fraction: f32) -> f64 {
    if count == 0 {
        return 100.0;
    }
    let f = f64::from(fraction.clamp(0.0, 1.0));
    let i = index.min(count - 1) as f64;
    50.0 + 50.0 * (i + f) / count as f64
}

/// Cuts down the number of events: emit when the stage, clip or step changes, the
/// percent moves by at least `step`, or the event is final. The step is the message up to
/// its first `:` ("Downloading audio (2 of 2)", "Making the dissolve between clips 1 and 2").
pub struct Throttle {
    step: f64,
    last: Option<(Stage, Option<u32>, f64, String)>,
}

fn step_of(message: &str) -> &str {
    message.split(':').next().unwrap_or(message)
}

impl Throttle {
    pub fn new(step: f64) -> Self {
        Self { step, last: None }
    }

    pub fn should_emit(&mut self, ev: &ProgressEvent) -> bool {
        let emit = match &self.last {
            None => true,
            Some((stage, clip, pct, msg)) => {
                ev.stage.is_final()
                    || *stage != ev.stage
                    || *clip != ev.clip
                    || (ev.percent - pct).abs() >= self.step
                    || step_of(msg) != step_of(&ev.message)
            }
        };
        if emit {
            self.last = Some((ev.stage, ev.clip, ev.percent, ev.message.clone()));
        }
        emit
    }
}

// ---------- one job at a time ----------

struct Active {
    id: u64,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
pub struct JobSlot {
    next_id: AtomicU64,
    active: Mutex<Option<Active>>,
}

pub const BUSY: &str = "A job is already running. Wait for it to finish or cancel it.";

impl JobSlot {
    /// Reserve the slot. Returns the new job id and its cancel flag.
    pub fn try_start(&self) -> Result<(u64, Arc<AtomicBool>), String> {
        let mut a = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if a.is_some() {
            return Err(BUSY.into());
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let cancel = Arc::new(AtomicBool::new(false));
        *a = Some(Active {
            id,
            cancel: cancel.clone(),
        });
        Ok((id, cancel))
    }

    /// Ask job `id` to stop. Returns false if it is not the running job.
    pub fn cancel(&self, id: u64) -> bool {
        let a = self.active.lock().unwrap_or_else(|e| e.into_inner());
        match a.as_ref() {
            Some(act) if act.id == id => {
                act.cancel.store(true, Ordering::SeqCst);
                true
            }
            _ => false,
        }
    }

    /// Release the slot if job `id` holds it.
    pub fn finish(&self, id: u64) {
        let mut a = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if a.as_ref().is_some_and(|act| act.id == id) {
            *a = None;
        }
    }

    pub fn is_busy(&self) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }
}

// ---------- runner ----------

#[derive(Debug, Clone, PartialEq)]
pub enum JobError {
    Cancelled,
    Failed(String),
    /// A tool failed: `message` is the error, `output` the last lines the tool printed
    /// (for the details and the log).
    Tool {
        message: String,
        output: String,
    },
}

impl From<CoreError> for JobError {
    fn from(e: CoreError) -> Self {
        match e {
            CoreError::Cancelled => JobError::Cancelled,
            e => JobError::Failed(e.to_string()),
        }
    }
}

impl From<DlError> for JobError {
    fn from(e: DlError) -> Self {
        match (e.base(), e.output()) {
            (DlError::Cancelled, _) => JobError::Cancelled,
            (base, Some(out)) => JobError::Tool {
                message: base.to_string(),
                output: out.to_string(),
            },
            (base, None) => JobError::Failed(base.to_string()),
        }
    }
}

/// The external steps of a job. The real implementation calls cc-download and cc-core.
///
/// Every step that runs a tool gets an activity sink for the tool's own lines and its steps.
pub trait Pipeline {
    fn validate_url(&self, url: &str) -> Result<VideoUrl, JobError>;
    /// The video info from the look-up when the user pressed Load, and how long ago that
    /// was, if it is still fresh: the job then skips its own look-up.
    fn cached_info(&self, _url: &VideoUrl) -> Option<(VideoInfo, Duration)> {
        None
    }
    fn fetch_info(
        &self,
        url: &VideoUrl,
        cancel: &Arc<AtomicBool>,
        activity: &mut dyn FnMut(ActivityLine),
    ) -> Result<VideoInfo, JobError>;
    fn download(
        &self,
        url: &VideoUrl,
        work_dir: &Path,
        cancel: &Arc<AtomicBool>,
        on_progress: &mut dyn FnMut(DlProgress),
        activity: &mut dyn FnMut(ActivityLine),
    ) -> Result<PathBuf, JobError>;
    /// Download only `sections` of the video: one file per section, in their order, each
    /// starting (its time 0) exactly at the section's start.
    fn download_sections(
        &self,
        _url: &VideoUrl,
        _sections: &[Section],
        _work_dir: &Path,
        _cancel: &Arc<AtomicBool>,
        _on_progress: &mut dyn FnMut(DlProgress),
        _activity: &mut dyn FnMut(ActivityLine),
    ) -> Result<Vec<PathBuf>, JobError> {
        Err(JobError::Failed(
            "Downloading only parts of a video is not available here.".into(),
        ))
    }
    /// Before anything is downloaded: the checks of the edit plan that need only the video's
    /// length from the look-up (e.g. a clip too short for its fades), so the user does not wait
    /// for a download to hear about them. Errors only where the downloaded video would fail
    /// too ([`early_plan_check`]). Default: nothing is checked early.
    fn check_plan_early(&self, _req: &CheckedRequest, _length: Duration) -> Result<(), JobError> {
        Ok(())
    }
    fn probe(
        &self,
        input: &Path,
        activity: &mut dyn FnMut(ActivityLine),
    ) -> Result<MediaInfo, JobError>;
    fn parse_ranges(&self, text: &str, duration: Duration) -> Result<Vec<TimeRange>, JobError>;
    fn validate_plan(&self, plan: &EditPlan, info: &MediaInfo) -> Result<(), JobError>;
    fn file_stem(&self, title: &str, id: &str) -> String;
    /// `work_dir` is the job's private work folder, for intermediate files.
    fn build_jobs(
        &self,
        input: &Path,
        out_dir: &Path,
        stem: &str,
        plan: &EditPlan,
        info: &MediaInfo,
        work_dir: &Path,
    ) -> Result<Vec<FfmpegJob>, JobError>;
    /// Returns the path actually written (it can differ from `job.output` if that name was
    /// taken meanwhile). `on_progress` gets the fraction and the label of the step running.
    /// [`Pipeline::build_jobs`] for clips cut from section files
    /// ([`cc_core::build_jobs_from_sources`]).
    fn build_jobs_from_sources(
        &self,
        sources: &[ClipSource],
        out_dir: &Path,
        stem: &str,
        plan: &EditPlan,
        info: &MediaInfo,
        work_dir: &Path,
    ) -> Result<Vec<FfmpegJob>, JobError> {
        Ok(cc_core::build_jobs_from_sources(
            sources, out_dir, stem, plan, info, work_dir,
        )?)
    }
    fn run(
        &self,
        job: &FfmpegJob,
        cancel: &Arc<AtomicBool>,
        on_progress: &mut dyn FnMut(f32, &str),
        activity: &mut dyn FnMut(ActivityLine),
    ) -> Result<PathBuf, JobError>;
}

/// Where a job runs and reports.
pub struct JobEnv<'a> {
    pub id: u64,
    pub cancel: Arc<AtomicBool>,
    /// Parent of the private work folder (the OS temp dir in the app).
    pub temp_parent: PathBuf,
    pub emit: &'a mut dyn FnMut(ProgressEvent),
    /// Called for every output file as soon as it is complete.
    pub on_output: &'a mut dyn FnMut(&Path),
    /// The job's activity lines (its steps and the tools' output), job id not yet attached.
    pub activity: &'a mut dyn FnMut(ActivityLine),
}

fn ev(id: u64, stage: Stage, percent: f64, message: impl Into<String>) -> ProgressEvent {
    ProgressEvent {
        job_id: id,
        stage,
        percent: (percent.clamp(0.0, 100.0) * 10.0).round() / 10.0,
        clip: None,
        clip_count: None,
        message: message.into(),
        outputs: vec![],
        details: None,
        downloaded_bytes: None,
        total_bytes: None,
        speed_bps: None,
        eta_secs: None,
    }
}

fn check_cancel(c: &AtomicBool) -> Result<(), JobError> {
    if c.load(Ordering::SeqCst) {
        Err(JobError::Cancelled)
    } else {
        Ok(())
    }
}

/// Longest error message shown in the UI.
pub const MAX_MESSAGE_CHARS: usize = 300;
/// Longest raw detail kept in [`ProgressEvent::details`] (room for a tool's last 40 lines).
const MAX_DETAILS_CHARS: usize = 8000;

/// Short plain-English text for common tool/OS failures found in `raw`.
fn known_failure(raw: &str) -> Option<&'static str> {
    let l = raw.to_ascii_lowercase();
    let has = |pats: &[&str]| pats.iter().any(|p| l.contains(p));
    Some(if mentions_disk_full(raw) {
        "A drive is full (the one with the temporary folder or the one with the output folder). Free up some space and try again."
    } else if has(&["read-only file system", "os error 30)"]) {
        "The output folder is on a read-only drive. Choose another output folder."
    } else if has(&[
        "permission denied",
        "access is denied",
        "operation not permitted",
        "os error 13)",
        "os error 5)",
        "os error 1)",
    ]) {
        "ClipCutter isn't allowed to write there. Choose another output folder (for example in Movies or Videos) and try again."
    } else if has(&["hardware accelerated av1 decoding", "av1"])
        && has(&[
            "failed to get pixel format",
            "hardware accelerated av1",
            "function not implemented",
        ])
    {
        "This video is in the AV1 format, which ClipCutter can't decode on this computer."
    } else {
        return None;
    })
}

/// True if `raw` says a drive is full.
pub(crate) fn mentions_disk_full(raw: &str) -> bool {
    let l = raw.to_ascii_lowercase();
    [
        "no space left on device",
        "not enough space on the disk",
        "disk full",
        "disk quota exceeded",
        "os error 112)",
        "os error 28)",
    ]
    .iter()
    .any(|p| l.contains(p))
}

/// A disk-full failure while writing into `dir` becomes a message saying which folder's drive
/// is full (`temp`: the temporary folder, else the output folder). Others pass through.
fn locate_disk_full(e: JobError, temp: bool, dir: &Path) -> JobError {
    match e {
        // A tool's error with its output (yt-dlp's `[Errno 28] No space left on device`): the
        // same message, the output kept for the details.
        JobError::Tool { message, output } => {
            match locate_disk_full(JobError::Failed(message), temp, dir) {
                JobError::Failed(message) => JobError::Tool { message, output },
                e => e,
            }
        }
        JobError::Failed(m) if !m.starts_with(DISK_FULL_PREFIX) && mentions_disk_full(&m) => {
            JobError::Failed(if temp {
                format!(
                    "{DISK_FULL_PREFIX} for the temporary files: the drive with the temporary \
                     folder ({}) is full. Free up space on that drive and try again.",
                    dir.display()
                )
            } else {
                format!(
                    "{DISK_FULL_PREFIX} in the output folder ({}): its drive is full. Free up \
                     space there or choose an output folder on another drive, and try again.",
                    dir.display()
                )
            })
        }
        e => e,
    }
}

/// Cut `s` to at most `max` characters, ending in "…" when cut.
fn cap_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// How cc-core's errors carrying ffmpeg's / ffprobe's own output start.
const FFMPEG_FAILED: &str = "ffmpeg failed:";
const FFPROBE_FAILED: &str = "ffprobe failed:";

/// (message for the UI, raw details) for a failure: known failures, and ffmpeg's or ffprobe's
/// own error output, get a short plain-English message and keep the raw text as details;
/// others are shown capped at [`MAX_MESSAGE_CHARS`], with the full text as details when it
/// was cut.
pub fn user_error(raw: &str) -> (String, Option<String>) {
    let raw = raw.trim();
    let details = || Some(cap_chars(raw, MAX_DETAILS_CHARS));
    // A bundled tool that could not be started at all ("Permission denied", "Access is
    // denied" from an antivirus, a missing file) is not about the output folder.
    if let Some(tool) = could_not_start(raw) {
        return (
            format!(
                "ClipCutter could not start {tool} (see the details). Try again; if it keeps \
                 happening, restart ClipCutter or reinstall it."
            ),
            details(),
        );
    }
    // Our own disk-space messages already say which drive; show them as they are.
    let ours = raw.starts_with(DISK_FULL_PREFIX);
    if let Some(short) = known_failure(raw).filter(|_| !ours) {
        return (short.to_string(), details());
    }
    // A tool's own error output (cc-core's Ffmpeg / Probe errors) is for the details only.
    if raw.starts_with(FFMPEG_FAILED) {
        return (
            "Processing the video failed: ffmpeg stopped with an error (see the details)."
                .to_string(),
            details(),
        );
    }
    if let Some(rest) = raw.strip_prefix(FFPROBE_FAILED) {
        let first = rest.lines().next().unwrap_or("").trim();
        if first.starts_with("timed out") {
            return (format!("ffprobe {first} (see the details)."), details());
        }
        return (
            "The downloaded video could not be read: ffprobe stopped with an error (see the \
             details)."
                .to_string(),
            details(),
        );
    }
    // Keep the start of the message (it says what failed) on one line.
    let one_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let msg = cap_chars(&one_line, MAX_MESSAGE_CHARS);
    let cut = msg != raw;
    (msg, if cut { details() } else { None })
}

/// The tool named in a "could not start <tool>: <reason>" error (cc-download, cc-core).
fn could_not_start(raw: &str) -> Option<&str> {
    let first = raw.lines().next()?;
    let rest = first.split_once("could not start ")?.1;
    let tool = rest.split(':').next()?.trim();
    (!tool.is_empty() && tool.len() <= 40).then_some(tool)
}

/// The end of `s`, at most `max` characters, starting with "…" when cut.
fn cap_chars_tail(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let mut out = String::from("…");
    out.extend(s.chars().skip(n - max.saturating_sub(1)));
    out
}

/// (message, details) for a tool failure: [`user_error`] of the message, with the tool's last
/// lines added to the details.
pub fn tool_error(message: &str, output: &str) -> (String, Option<String>) {
    let (msg, details) = user_error(message);
    let output = output.trim();
    if output.is_empty() {
        return (msg, details);
    }
    let head = details.unwrap_or_else(|| message.trim().to_string());
    let room = MAX_DETAILS_CHARS.saturating_sub(head.chars().count() + 2);
    (
        msg,
        Some(format!("{head}\n\n{}", cap_chars_tail(output, room))),
    )
}

/// Run one job to the end and return the final event (done / error / cancelled),
/// which the caller emits after releasing the job slot. Non-final events go
/// through `env.emit`. The work folder is always removed before returning, and a
/// panic anywhere in the steps becomes an error event (so the caller still frees the slot).
pub fn run_job(p: &dyn Pipeline, req: &CheckedRequest, env: &mut JobEnv) -> ProgressEvent {
    let id = env.id;
    let mut outputs: Vec<PathBuf> = Vec::new();
    let mut work: Option<tempfile::TempDir> = None;
    (env.activity)(ActivityLine::app(format!(
        "Job {id} started: {}, {}",
        match req.mode {
            OutputMode::Separate => "separate clips",
            OutputMode::Joined => "one joined video",
        },
        describe_transitions(&req.transitions)
    )));
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_steps(p, req, env, &mut work, &mut outputs)
    }))
    .unwrap_or_else(|panic| {
        let what = panic
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        Err(JobError::Failed(format!("Internal error: {what}")))
    });
    let cleanup = work.map(|w| {
        let path = w.path().to_path_buf();
        w.close()
            .or_else(|_| cc_download::remove_dir_all_retry(&path))
    });
    let outs: Vec<String> = outputs
        .iter()
        .map(|o| o.to_string_lossy().into_owned())
        .collect();
    let mut last = match res {
        Ok(()) => {
            let n = outs.len();
            let msg = if n == 1 {
                "Done: 1 file saved.".to_string()
            } else {
                format!("Done: {n} files saved.")
            };
            ev(id, Stage::Done, 100.0, msg)
        }
        Err(JobError::Cancelled) => ev(id, Stage::Cancelled, 0.0, "Cancelled."),
        Err(e) => {
            let (raw, (msg, details)) = match &e {
                JobError::Tool { message, output } => (message, tool_error(message, output)),
                JobError::Failed(m) => (m, user_error(m)),
                JobError::Cancelled => unreachable!(),
            };
            // The tool's own output goes to the log too, not only to the details.
            let (source, log_details) = match &e {
                JobError::Tool { output, .. } => (Source::YtDlp, Some(output.as_str())),
                _ => (
                    crate::activity::error_source(raw),
                    details.as_deref().filter(|d| d.trim() != msg.trim()),
                ),
            };
            for l in crate::activity::failure_lines(&msg, log_details, source) {
                (env.activity)(l);
            }
            ProgressEvent {
                details,
                ..ev(id, Stage::Error, 0.0, msg)
            }
        }
    };
    match last.stage {
        Stage::Done => (env.activity)(ActivityLine::app(last.message.clone())),
        Stage::Cancelled => {
            (env.activity)(ActivityLine::new(Level::Warn, Source::App, "Cancelled."))
        }
        _ => {}
    }
    if let Some(Err(e)) = cleanup {
        if last.stage == Stage::Done {
            last.message
                .push_str(&format!(" (Could not remove the temporary folder: {e})"));
        }
    }
    last.outputs = outs;
    last
}

fn describe_transitions(t: &Transitions) -> String {
    let mut v = Vec::new();
    if t.fade_in {
        v.push("fade in");
    }
    if t.fade_out {
        v.push("fade out");
    }
    if t.between {
        v.push("dissolves between clips");
    }
    if v.is_empty() {
        "no transitions".into()
    } else {
        format!("{} ({:.1} s)", v.join(", "), t.duration.as_secs_f64())
    }
}

/// "3:32" / "1:02:03.5" for the log.
pub(crate) fn clock(d: Duration) -> String {
    let ms = d.as_millis() as u64;
    let (h, m, s, f) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
    let frac = if f == 0 {
        String::new()
    } else {
        format!(".{}", format!("{f:03}").trim_end_matches('0'))
    };
    if h > 0 {
        format!("{h}:{m:02}:{s:02}{frac}")
    } else {
        format!("{m}:{s:02}{frac}")
    }
}

/// Create and delete a small hidden file, so an unwritable folder fails before the download.
pub fn check_writable(dir: &Path) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = tempfile::Builder::new()
        .prefix(".ClipCutter-write-test-")
        .rand_bytes(8)
        .tempfile_in(dir)?;
    f.write_all(b"ClipCutter")?;
    f.as_file().sync_all()?;
    f.close()
}

/// The download-stage event for yt-dlp's progress.
fn download_event(id: u64, d: &DlProgress) -> ProgressEvent {
    ProgressEvent {
        downloaded_bytes: d.downloaded_bytes,
        total_bytes: d.total_bytes,
        speed_bps: d.speed_bps,
        eta_secs: d.eta_secs,
        ..ev(
            id,
            Stage::Download,
            download_percent(d.fraction),
            d.describe(),
        )
    }
}

/// Sends a progress event through the given emitter (the job's own, borrowed per call).
type SendEvent<'a> = dyn FnMut(ProgressEvent, &mut dyn FnMut(ProgressEvent)) + 'a;

/// The whole video: download, read and plan the jobs.
fn whole_video(
    p: &dyn Pipeline,
    req: &CheckedRequest,
    env: &mut JobEnv,
    url: &VideoUrl,
    info: &VideoInfo,
    work_path: &Path,
    send: &mut SendEvent<'_>,
) -> Result<crate::parts::Prepared, JobError> {
    let id = env.id;
    let cancel = env.cancel.clone();
    let temp_full = |e: JobError| locate_disk_full(e, true, &env.temp_parent);
    let input = {
        let emit = &mut *env.emit;
        let mut on = |d: DlProgress| send(download_event(id, &d), emit);
        p.download(url, work_path, &cancel, &mut on, env.activity)
            .map_err(temp_full)?
    };
    check_cancel(&cancel)?;

    send(
        ev(id, Stage::Probe, 50.0, "Reading the downloaded video"),
        env.emit,
    );
    let media = p.probe(&input, env.activity)?;
    check_cancel(&cancel)?;
    (env.activity)(ActivityLine::app(format!(
        "Downloaded video: {}",
        describe_media(&media)
    )));

    let ranges = p.parse_ranges(&req.ranges_text, media.duration)?;
    let plan = make_plan(req, ranges);
    p.validate_plan(&plan, &media)?;
    let stem = p.file_stem(&info.title, &info.id);
    let jobs = p.build_jobs(&input, &req.output_dir, &stem, &plan, &media, work_path)?;
    let src_bytes = std::fs::metadata(&input).map(|m| m.len()).unwrap_or(0);
    Ok(crate::parts::Prepared {
        src_duration: media.duration,
        jobs,
        src_bytes,
    })
}

/// "1920x1080, 30 fps, 3:32, with audio" for the log.
pub(crate) fn describe_media(media: &MediaInfo) -> String {
    format!(
        "{}x{}, {}, {}, {}",
        media.width,
        media.height,
        match media.fps {
            (n, d) if n > 0 && d > 0 =>
                format!("{:.3} fps", f64::from(n) / f64::from(d)).replace(".000 ", " "),
            _ => "unknown frame rate".into(),
        },
        clock(media.duration),
        if media.has_audio {
            "with audio"
        } else {
            "no audio"
        }
    )
}

fn run_steps(
    p: &dyn Pipeline,
    req: &CheckedRequest,
    env: &mut JobEnv,
    work: &mut Option<tempfile::TempDir>,
    outputs: &mut Vec<PathBuf>,
) -> Result<(), JobError> {
    let id = env.id;
    let cancel = env.cancel.clone();
    let mut throttle = Throttle::new(1.0);
    let mut send = |e: ProgressEvent, emit: &mut dyn FnMut(ProgressEvent)| {
        if throttle.should_emit(&e) {
            emit(e);
        }
    };

    send(ev(id, Stage::Info, 0.0, "Getting the video info"), env.emit);
    let url = p.validate_url(&req.url)?;
    let info = match p.cached_info(&url) {
        Some((info, age)) => {
            (env.activity)(ActivityLine::app(format!(
                "Using the video info from when you loaded it ({} s ago)",
                age.as_secs()
            )));
            info
        }
        None => p.fetch_info(&url, &cancel, env.activity)?,
    };
    check_cancel(&cancel)?;
    (env.activity)(ActivityLine::app(match info.duration {
        Some(d) => format!("Video {} is {} long", url.canonical(), clock(d)),
        None => format!("Video {}: length unknown", url.canonical()),
    }));
    if let Some(d) = info.duration {
        p.check_plan_early(req, d)?;
    }

    let out_full = |e: JobError| locate_disk_full(e, false, &req.output_dir);
    let temp_full = |e: JobError| locate_disk_full(e, true, &env.temp_parent);
    std::fs::create_dir_all(&req.output_dir).map_err(|e| {
        out_full(JobError::Failed(format!(
            "Cannot create the output folder: {e}"
        )))
    })?;
    check_writable(&req.output_dir).map_err(|e| {
        out_full(JobError::Failed(format!(
            "Can't write to the output folder: {e}"
        )))
    })?;
    let dir = crate::paths::private_work_dir(&env.temp_parent).map_err(|e| {
        temp_full(JobError::Failed(format!(
            "Cannot create a temporary folder: {e}"
        )))
    })?;
    let work_path = dir.path().to_path_buf();
    *work = Some(dir);

    send(
        ev(id, Stage::Download, 0.0, "Starting the download"),
        env.emit,
    );
    let mut prepared = None;
    if let Some(sections) = crate::parts::sections_for(p, req, &info, env.activity) {
        let stem = p.file_stem(&info.title, &info.id);
        let files = {
            let emit = &mut *env.emit;
            let mut on = |d: DlProgress| send(download_event(id, &d), emit);
            p.download_sections(&url, &sections, &work_path, &cancel, &mut on, env.activity)
        };
        let result = match files {
            Ok(files) => {
                check_cancel(&cancel)?;
                send(
                    ev(id, Stage::Probe, 50.0, "Reading the downloaded parts"),
                    env.emit,
                );
                let r = crate::parts::prepare(
                    p,
                    req,
                    &info,
                    &sections,
                    &files,
                    &stem,
                    &work_path,
                    env.activity,
                );
                if r.is_err() {
                    for f in &files {
                        let _ = cc_download::remove_file_retry(f);
                    }
                }
                r
            }
            Err(e) => Err(crate::parts::PartsError::Fallback(e)),
        };
        match result {
            Ok(x) => prepared = Some(x),
            Err(crate::parts::PartsError::Fatal(e)) => return Err(e),
            Err(crate::parts::PartsError::Fallback(e)) => {
                if !crate::parts::may_fall_back(&e) {
                    return Err(temp_full(e));
                }
                let why = match &e {
                    JobError::Tool { message, .. } | JobError::Failed(message) => message.clone(),
                    JobError::Cancelled => "cancelled".into(),
                };
                (env.activity)(ActivityLine::new(
                    Level::Warn,
                    Source::App,
                    format!(
                        "Downloading only the selected parts did not work ({}). Downloading the \
                         whole video instead.",
                        cap_chars(why.trim(), MAX_MESSAGE_CHARS)
                    ),
                ));
                check_cancel(&cancel)?;
                send(
                    ev(
                        id,
                        Stage::Download,
                        0.0,
                        "Downloading the whole video instead",
                    ),
                    env.emit,
                );
            }
        }
    }
    let crate::parts::Prepared {
        jobs,
        src_bytes,
        src_duration,
    } = match prepared {
        Some(x) => x,
        None => whole_video(p, req, env, &url, &info, &work_path, &mut send)?,
    };
    // Fail now rather than after an hour of encoding if a drive is too full.
    let need = cc_core::estimate_disk_use(&jobs, src_bytes, src_duration);
    crate::disk::check_space(need, &work_path, &req.output_dir, &crate::disk::free_space)
        .map_err(JobError::Failed)?;
    let n = jobs.len();
    for (i, job) in jobs.iter().enumerate() {
        check_cancel(&cancel)?;
        let clip = Some(i as u32 + 1);
        let count = Some(n as u32);
        let mk = |pct: f64, label: &str| ProgressEvent {
            clip,
            clip_count: count,
            ..ev(id, Stage::Process, pct, label)
        };
        let first = job.prepare.first().map_or(&job.label, |s| &s.label);
        send(mk(process_percent(i, n, 0.0), first), env.emit);
        {
            let emit = &mut *env.emit;
            let mut on = |f: f32, label: &str| send(mk(process_percent(i, n, f), label), emit);
            let written = p.run(job, &cancel, &mut on, env.activity)?;
            (env.activity)(ActivityLine::app(format!("Saved {}", written.display())));
            (env.on_output)(&written);
            outputs.push(written);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn req() -> JobRequest {
        JobRequest {
            url: "https://youtu.be/dQw4w9WgXcQ".into(),
            ranges_text: "0:10 - 0:20".into(),
            mode: OutputMode::Joined,
            fade_in: true,
            fade_out: false,
            between: true,
            dissolve_secs: 0.5,
            output_dir: if cfg!(windows) {
                "C:\\out".into()
            } else {
                "/out".into()
            },
            sections_only: false,
        }
    }

    #[test]
    fn request_deserializes_from_camel_case() {
        let j = r#"{"url":"u","rangesText":"","mode":"separate","fadeIn":false,"fadeOut":true,
                    "between":true,"dissolveSecs":1.5,"outputDir":"/x"}"#;
        let r: JobRequest = serde_json::from_str(j).unwrap();
        assert_eq!(r.mode, OutputMode::Separate);
        assert!(r.fade_out && r.between);
        assert_eq!(r.dissolve_secs, 1.5);
        // Older front ends send no sectionsOnly: whole video.
        assert!(!r.sections_only);
        let mut on: JobRequest = serde_json::from_str(
            &j.replace(r#""outputDir""#, r#""sectionsOnly":true,"outputDir""#),
        )
        .unwrap();
        // "/x" is not a full path on Windows
        on.output_dir = req().output_dir;
        assert!(on.sections_only && check_request(&on).unwrap().sections_only);
        assert!(serde_json::from_str::<JobRequest>(&j.replace("separate", "both")).is_err());
    }

    #[test]
    fn check_request_ok_and_transitions() {
        let c = check_request(&req()).unwrap();
        assert!(c.transitions.between && c.transitions.fade_in && !c.transitions.fade_out);
        assert_eq!(c.transitions.duration, Duration::from_millis(500));
        let mut r = req();
        r.mode = OutputMode::Separate;
        let c = check_request(&r).unwrap();
        assert!(
            !c.transitions.between,
            "between never applies to separate clips"
        );
    }

    #[test]
    fn check_request_rejects_bad_input() {
        let bad = |f: &dyn Fn(&mut JobRequest)| {
            let mut r = req();
            f(&mut r);
            check_request(&r).unwrap_err()
        };
        assert!(bad(&|r| r.url = "  ".into()).contains("link"));
        assert!(bad(&|r| r.url = "x".repeat(MAX_URL_LEN + 1)).contains("too long"));
        assert!(bad(&|r| r.ranges_text = "1".repeat(MAX_RANGES_TEXT_LEN + 1)).contains("too long"));
        assert!(bad(&|r| r.dissolve_secs = 0.05).contains("between"));
        assert!(bad(&|r| r.dissolve_secs = 5.01).contains("between"));
        assert!(bad(&|r| r.dissolve_secs = f64::NAN).contains("between"));
        assert!(bad(&|r| r.output_dir = "".into()).contains("output folder"));
        assert!(bad(&|r| r.output_dir = "relative/dir".into()).contains("full path"));
    }

    #[test]
    fn dissolve_ignored_without_transitions() {
        let mut r = req();
        r.fade_in = false;
        r.between = false;
        r.dissolve_secs = 99.0;
        let c = check_request(&r).unwrap();
        assert_eq!(
            c.transitions.duration,
            Duration::from_secs_f64(DEFAULT_DISSOLVE)
        );
        // between in separate mode does not count as a transition
        r.mode = OutputMode::Separate;
        r.between = true;
        assert!(check_request(&r).is_ok());
    }

    #[test]
    fn ranges_check_shapes() {
        let ok = ranges_check(Ok(vec![TimeRange {
            start: Duration::from_millis(1500),
            end: Duration::from_secs(3),
        }]));
        assert_eq!(
            serde_json::to_value(&ok).unwrap(),
            serde_json::json!({"ok": true, "ranges": [{"start": 1.5, "end": 3.0}], "error": null})
        );
        let err = ranges_check(Err(CoreError::BadRange("line 2: end before start".into())));
        assert!(!err.ok && err.ranges.is_empty());
        assert_eq!(err.error.as_deref(), Some("line 2: end before start"));
    }

    #[test]
    fn duration_secs_conversion() {
        assert_eq!(duration_from_secs(12.5), Some(Duration::from_millis(12500)));
        assert_eq!(duration_from_secs(0.0), None);
        assert_eq!(duration_from_secs(-3.0), None);
        assert_eq!(duration_from_secs(f64::INFINITY), None);
        assert_eq!(duration_from_secs(f64::NAN), None);
    }

    #[test]
    fn thumbnails_restricted_to_ytimg() {
        assert_eq!(
            safe_thumbnail(Some("https://i.ytimg.com/vi/abc/maxresdefault.jpg")).as_deref(),
            Some("https://i.ytimg.com/vi/abc/maxresdefault.jpg")
        );
        assert_eq!(
            safe_thumbnail(Some("http://i.ytimg.com/vi/abc/a.jpg")),
            None
        );
        assert_eq!(
            safe_thumbnail(Some("https://i.ytimg.com.evil.com/a.jpg")),
            None
        );
        assert_eq!(
            safe_thumbnail(Some("https://evil.com/https://i.ytimg.com/")),
            None
        );
        assert_eq!(safe_thumbnail(Some("https://i.ytimg.com/a b.jpg")), None);
        assert_eq!(safe_thumbnail(None), None);
    }

    #[test]
    fn video_info_dto_fallback_thumbnail() {
        let v = VideoInfo {
            id: "dQw4w9WgXcQ".into(),
            title: "<b>t</b>".into(),
            duration: Some(Duration::from_secs(212)),
            thumbnail: Some("https://evil.example/x.jpg".into()),
        };
        let d = video_info_dto(&v);
        assert_eq!(
            d.thumbnail.as_deref(),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg")
        );
        assert_eq!(d.duration_secs, Some(212.0));
        assert_eq!(d.title, "<b>t</b>");
        let json = serde_json::to_value(&d).unwrap();
        assert!(json.get("durationSecs").is_some());
        let v2 = VideoInfo {
            id: "../x".into(),
            thumbnail: None,
            ..v
        };
        assert_eq!(video_info_dto(&v2).thumbnail, None);
    }

    #[test]
    fn event_json_matches_spec() {
        let mut e = ev(7, Stage::Process, 62.345, "Processing clip 1 of 3…");
        e.clip = Some(1);
        e.clip_count = Some(3);
        e.outputs = vec!["/o/a.mp4".into()];
        assert_eq!(
            serde_json::to_value(&e).unwrap(),
            serde_json::json!({"jobId":7,"stage":"process","percent":62.3,"clip":1,"clipCount":3,
                               "message":"Processing clip 1 of 3…","outputs":["/o/a.mp4"]})
        );
        for (s, name) in [
            (Stage::Info, "info"),
            (Stage::Download, "download"),
            (Stage::Probe, "probe"),
            (Stage::Done, "done"),
            (Stage::Error, "error"),
            (Stage::Cancelled, "cancelled"),
        ] {
            assert_eq!(serde_json::to_value(s).unwrap(), serde_json::json!(name));
        }
    }

    #[test]
    fn percent_mapping() {
        assert_eq!(download_percent(0.0), 0.0);
        assert_eq!(download_percent(0.5), 25.0);
        assert_eq!(download_percent(1.0), 50.0);
        assert_eq!(download_percent(7.0), 50.0);
        assert_eq!(download_percent(-1.0), 0.0);
        assert_eq!(process_percent(0, 1, 0.0), 50.0);
        assert_eq!(process_percent(0, 1, 1.0), 100.0);
        assert_eq!(process_percent(0, 2, 1.0), 75.0);
        assert_eq!(process_percent(1, 2, 0.5), 87.5);
        assert_eq!(process_percent(5, 2, 1.0), 100.0);
        assert_eq!(process_percent(0, 0, 0.0), 100.0);
    }

    #[test]
    fn throttle_skips_small_steps() {
        let mut t = Throttle::new(0.5);
        let e = |s, p| ev(1, s, p, "");
        assert!(t.should_emit(&e(Stage::Download, 0.0)));
        assert!(!t.should_emit(&e(Stage::Download, 0.2)));
        assert!(t.should_emit(&e(Stage::Download, 0.6)));
        assert!(t.should_emit(&e(Stage::Probe, 0.6)));
        assert!(t.should_emit(&e(Stage::Done, 0.6)));
    }

    #[test]
    fn slot_allows_one_job() {
        let s = JobSlot::default();
        let (a, ca) = s.try_start().unwrap();
        assert!(s.is_busy());
        assert_eq!(s.try_start().unwrap_err(), BUSY);
        assert!(!s.cancel(a + 1));
        assert!(!ca.load(Ordering::SeqCst));
        assert!(s.cancel(a));
        assert!(ca.load(Ordering::SeqCst));
        s.finish(a + 1);
        assert!(s.is_busy(), "finishing another id does not free the slot");
        s.finish(a);
        assert!(!s.is_busy());
        let (b, cb) = s.try_start().unwrap();
        assert!(b > a);
        assert!(
            !cb.load(Ordering::SeqCst),
            "new job gets a fresh cancel flag"
        );
    }

    // ---- runner with a fake pipeline ----

    #[derive(Default)]
    struct Fake {
        fail_at: Option<&'static str>,
        cancel_at: Option<&'static str>,
        panic_at: Option<&'static str>,
        clips: usize,
        work_dirs: RefCell<Vec<PathBuf>>,
        plan: RefCell<Option<EditPlan>>,
        out_dir: PathBuf,
        /// What `cached_info` returns (title, age).
        cached: Option<(&'static str, Duration)>,
        info_calls: RefCell<usize>,
    }

    impl Fake {
        fn step(&self, name: &'static str, cancel: &Arc<AtomicBool>) -> Result<(), JobError> {
            if self.panic_at == Some(name) {
                panic!("{name} exploded");
            }
            if self.cancel_at == Some(name) {
                cancel.store(true, Ordering::SeqCst);
                return Err(JobError::Cancelled);
            }
            if self.fail_at == Some(name) {
                return Err(JobError::Failed(format!("{name} broke")));
            }
            Ok(())
        }
    }

    impl Pipeline for Fake {
        fn validate_url(&self, url: &str) -> Result<VideoUrl, JobError> {
            self.step("url", &Arc::new(AtomicBool::new(false)))?;
            assert!(url.contains("youtu"));
            Ok(VideoUrl {
                id: "dQw4w9WgXcQ".into(),
            })
        }
        fn cached_info(&self, url: &VideoUrl) -> Option<(VideoInfo, Duration)> {
            self.cached.map(|(title, age)| {
                (
                    VideoInfo {
                        id: url.id.clone(),
                        title: title.into(),
                        duration: None,
                        thumbnail: None,
                    },
                    age,
                )
            })
        }
        fn fetch_info(
            &self,
            url: &VideoUrl,
            c: &Arc<AtomicBool>,
            activity: &mut dyn FnMut(ActivityLine),
        ) -> Result<VideoInfo, JobError> {
            *self.info_calls.borrow_mut() += 1;
            activity(ActivityLine::new(
                Level::Debug,
                Source::YtDlp,
                "[debug] fake",
            ));
            self.step("info", c)?;
            Ok(VideoInfo {
                id: url.id.clone(),
                title: "Title".into(),
                duration: None,
                thumbnail: None,
            })
        }
        fn download(
            &self,
            url: &VideoUrl,
            work: &Path,
            c: &Arc<AtomicBool>,
            on: &mut dyn FnMut(DlProgress),
            _: &mut dyn FnMut(ActivityLine),
        ) -> Result<PathBuf, JobError> {
            assert!(work.is_dir());
            self.work_dirs.borrow_mut().push(work.to_path_buf());
            let f = work.join(format!("{}.mp4", url.id));
            std::fs::write(&f, b"video").unwrap();
            for i in 0..=100 {
                on(DlProgress {
                    fraction: i as f32 / 100.0,
                    stream: 1,
                    streams: 1,
                    downloaded_bytes: Some(i * 1_000_000),
                    total_bytes: Some(100_000_000),
                    speed_bps: Some(2_000_000.0),
                    eta_secs: Some((100 - i) as f64 / 2.0),
                    merging: false,
                    part: 0,
                    parts: 0,
                });
            }
            self.step("download", c)?;
            Ok(f)
        }
        fn probe(
            &self,
            input: &Path,
            _: &mut dyn FnMut(ActivityLine),
        ) -> Result<MediaInfo, JobError> {
            assert!(input.exists());
            self.step("probe", &Arc::new(AtomicBool::new(false)))?;
            Ok(MediaInfo {
                duration: Duration::from_secs(60),
                has_audio: true,
                width: 640,
                height: 360,
                fps: (30, 1),
                sar: (1, 1),
                full_range: false,
                start: Duration::ZERO,
            })
        }
        fn parse_ranges(&self, text: &str, d: Duration) -> Result<Vec<TimeRange>, JobError> {
            self.step("ranges", &Arc::new(AtomicBool::new(false)))?;
            assert_eq!(text, "0:10 - 0:20");
            assert_eq!(d, Duration::from_secs(60));
            Ok(vec![TimeRange {
                start: Duration::from_secs(10),
                end: Duration::from_secs(20),
            }])
        }
        fn validate_plan(&self, plan: &EditPlan, _: &MediaInfo) -> Result<(), JobError> {
            *self.plan.borrow_mut() = Some(plan.clone());
            self.step("plan", &Arc::new(AtomicBool::new(false)))
        }
        fn file_stem(&self, title: &str, _id: &str) -> String {
            title.to_string()
        }
        fn build_jobs(
            &self,
            _: &Path,
            out: &Path,
            stem: &str,
            _: &EditPlan,
            _: &MediaInfo,
            work: &Path,
        ) -> Result<Vec<FfmpegJob>, JobError> {
            assert!(work.is_dir(), "build gets the job's work folder");
            assert_eq!(
                Some(work),
                self.work_dirs.borrow().last().map(|p| p.as_path())
            );
            self.step("build", &Arc::new(AtomicBool::new(false)))?;
            Ok((1..=self.clips)
                .map(|i| FfmpegJob {
                    prepare: vec![],
                    work: None,
                    files: vec![],
                    args: vec![],
                    output: out.join(format!("{stem} - clip {i:02}.mp4")),
                    expected_duration: Duration::from_secs(10),
                    label: format!("Cutting clip {i} of {}", self.clips),
                })
                .collect())
        }
        fn run(
            &self,
            job: &FfmpegJob,
            c: &Arc<AtomicBool>,
            on: &mut dyn FnMut(f32, &str),
            _: &mut dyn FnMut(ActivityLine),
        ) -> Result<PathBuf, JobError> {
            on(0.5, &job.label);
            on(1.0, &job.label);
            if job.output.to_string_lossy().contains("clip 02") {
                self.step("run2", c)?;
            }
            // The name was taken meanwhile: run writes "(2)" instead.
            if job.output.to_string_lossy().contains("clip 03") {
                return Ok(job.output.with_file_name("Title - clip 03 (2).mp4"));
            }
            Ok(job.output.clone())
        }
    }

    struct Outcome {
        events: Vec<ProgressEvent>,
        activity: Vec<ActivityLine>,
        last: ProgressEvent,
        registered: Vec<PathBuf>,
        temp_parent: tempfile::TempDir,
    }

    fn run_fake(fake: &mut Fake) -> Outcome {
        let temp_parent = tempfile::tempdir().unwrap();
        fake.out_dir = temp_parent.path().join("out");
        let mut r = req();
        r.output_dir = fake.out_dir.to_string_lossy().into_owned();
        let checked = check_request(&r).unwrap();
        let mut events = vec![];
        let mut registered = vec![];
        let mut emit = |e: ProgressEvent| events.push(e);
        let mut on_output = |p: &Path| registered.push(p.to_path_buf());
        let mut activity = vec![];
        let mut on_activity = |l: ActivityLine| activity.push(l);
        let mut env = JobEnv {
            id: 3,
            cancel: Arc::new(AtomicBool::new(false)),
            temp_parent: temp_parent.path().to_path_buf(),
            emit: &mut emit,
            on_output: &mut on_output,
            activity: &mut on_activity,
        };
        let last = run_job(&*fake, &checked, &mut env);
        Outcome {
            events,
            activity,
            last,
            registered,
            temp_parent,
        }
    }

    fn only_out_dir_left(o: &Outcome) -> bool {
        let names: Vec<_> = std::fs::read_dir(o.temp_parent.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.iter().all(|n| n == "out")
    }

    #[test]
    fn runner_success_events_and_cleanup() {
        let mut f = Fake {
            clips: 3,
            ..Default::default()
        };
        let o = run_fake(&mut f);
        assert_eq!(o.last.stage, Stage::Done, "{:?}", o.last);
        assert_eq!(o.last.percent, 100.0);
        assert_eq!(o.last.outputs.len(), 3);
        assert_eq!(o.registered.len(), 3);
        // The path run() actually wrote is reported and registered.
        assert!(o.last.outputs[2].ends_with("Title - clip 03 (2).mp4"));
        assert!(o.registered[2].ends_with("Title - clip 03 (2).mp4"));
        assert_eq!(o.last.details, None);
        assert!(o.last.message.contains("3 files"));
        assert!(o
            .events
            .iter()
            .all(|e| e.job_id == 3 && !e.stage.is_final()));
        // percents never go backwards and stay in range
        let mut prev = 0.0;
        for e in &o.events {
            assert!(e.percent >= prev && e.percent <= 100.0, "{e:?}");
            prev = e.percent;
        }
        let stages: Vec<Stage> = o.events.iter().map(|e| e.stage).collect();
        assert_eq!(stages.first(), Some(&Stage::Info));
        assert!(stages.contains(&Stage::Download) && stages.contains(&Stage::Probe));
        let dl: Vec<_> = o
            .events
            .iter()
            .filter(|e| e.stage == Stage::Download)
            .collect();
        assert!(dl.len() < 101, "throttled");
        assert_eq!(dl.last().unwrap().percent, 50.0);
        let proc: Vec<_> = o
            .events
            .iter()
            .filter(|e| e.stage == Stage::Process)
            .collect();
        assert_eq!(proc.first().unwrap().clip, Some(1));
        assert_eq!(proc.last().unwrap().clip, Some(3));
        assert!(proc.iter().all(|e| e.clip_count == Some(3)));
        assert!(proc.iter().any(|e| e.message == "Cutting clip 2 of 3"));
        // work dir removed, output dir created
        let wd = f.work_dirs.borrow()[0].clone();
        assert!(!wd.exists());
        assert!(f.out_dir.is_dir());
        assert!(only_out_dir_left(&o));
        // plan carries the request settings
        let plan = f.plan.borrow().clone().unwrap();
        assert_eq!(plan.mode, OutputMode::Joined);
        assert!(plan.transitions.fade_in && plan.transitions.between);
        assert_eq!(plan.ranges.len(), 1);
    }

    #[test]
    fn runner_error_cleans_up_at_every_step() {
        for step in [
            "url", "info", "download", "probe", "ranges", "plan", "build", "run2",
        ] {
            let mut f = Fake {
                clips: 3,
                fail_at: Some(step),
                ..Default::default()
            };
            let o = run_fake(&mut f);
            assert_eq!(o.last.stage, Stage::Error, "{step}");
            assert_eq!(o.last.message, format!("{step} broke"));
            assert!(only_out_dir_left(&o), "{step}: temp dir left behind");
            for wd in f.work_dirs.borrow().iter() {
                assert!(!wd.exists());
            }
            if step == "run2" {
                assert_eq!(o.last.outputs.len(), 1, "finished clips are still reported");
                assert_eq!(o.registered.len(), 1);
            } else {
                assert!(o.last.outputs.is_empty());
            }
        }
    }

    #[test]
    fn runner_cancel_cleans_up() {
        for step in ["info", "download", "run2"] {
            let mut f = Fake {
                clips: 2,
                cancel_at: Some(step),
                ..Default::default()
            };
            let o = run_fake(&mut f);
            assert_eq!(o.last.stage, Stage::Cancelled, "{step}");
            assert!(only_out_dir_left(&o), "{step}");
        }
    }

    #[test]
    fn runner_panic_becomes_error_event_and_cleans_up() {
        // Security L1: the caller gets a final event (and so frees the job slot).
        for step in ["info", "download", "build", "run2"] {
            let mut f = Fake {
                clips: 2,
                panic_at: Some(step),
                ..Default::default()
            };
            let o = run_fake(&mut f);
            assert_eq!(o.last.stage, Stage::Error, "{step}");
            assert!(
                o.last.message.contains("Internal error"),
                "{}",
                o.last.message
            );
            assert!(o.last.message.contains(&format!("{step} exploded")));
            assert!(only_out_dir_left(&o), "{step}: temp dir left behind");
        }
        // With the slot, as the app uses it.
        let slot = JobSlot::default();
        let (id, _) = slot.try_start().unwrap();
        let mut f = Fake {
            clips: 1,
            panic_at: Some("probe"),
            ..Default::default()
        };
        let last = run_fake(&mut f).last;
        slot.finish(id);
        assert!(last.stage.is_final());
        assert!(!slot.is_busy());
    }

    #[cfg(unix)]
    #[test]
    fn unwritable_output_folder_fails_before_download() {
        use std::os::unix::fs::PermissionsExt;
        let temp_parent = tempfile::tempdir().unwrap();
        let out = temp_parent.path().join("ro");
        std::fs::create_dir(&out).unwrap();
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o500)).unwrap();
        // root can write anyway; nothing to test then.
        if check_writable(&out).is_ok() {
            return;
        }
        let f = Fake {
            clips: 1,
            ..Default::default()
        };
        let mut r = req();
        r.output_dir = out.to_string_lossy().into_owned();
        let checked = check_request(&r).unwrap();
        let mut events = vec![];
        let mut emit = |e: ProgressEvent| events.push(e);
        let mut on_output = |_: &Path| {};
        let mut env = JobEnv {
            id: 1,
            cancel: Arc::new(AtomicBool::new(false)),
            temp_parent: temp_parent.path().to_path_buf(),
            emit: &mut emit,
            on_output: &mut on_output,
            activity: &mut cc_core::activity::discard,
        };
        let last = run_job(&f, &checked, &mut env);
        assert_eq!(last.stage, Stage::Error);
        assert!(f.work_dirs.borrow().is_empty(), "nothing downloaded");
        assert!(events.iter().all(|e| e.stage != Stage::Download));
        assert!(last.message.len() <= 300 * 4);
        assert!(
            last.details
                .as_deref()
                .unwrap_or(&last.message)
                .contains("Can't write to the output folder"),
            "{last:?}"
        );
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0);
    }

    #[test]
    fn download_events_carry_bytes_speed_and_plain_words() {
        let mut f = Fake {
            clips: 3,
            ..Default::default()
        };
        let o = run_fake(&mut f);
        let dl: Vec<&ProgressEvent> = o
            .events
            .iter()
            .filter(|e| e.stage == Stage::Download && e.downloaded_bytes.is_some())
            .collect();
        let mid = dl
            .iter()
            .find(|e| e.downloaded_bytes == Some(50_000_000))
            .unwrap();
        assert_eq!(mid.total_bytes, Some(100_000_000));
        assert_eq!(mid.speed_bps, Some(2_000_000.0));
        assert_eq!(mid.eta_secs, Some(25.0));
        assert_eq!(
            mid.message,
            "Downloading video: 50 MB of 100 MB, 2.0 MB/s, about 25 s left"
        );
        let j = serde_json::to_value(mid).unwrap();
        assert_eq!(j["downloadedBytes"], 50_000_000);
        assert_eq!(j["totalBytes"], 100_000_000);
        assert_eq!(j["speedBps"], 2_000_000.0);
        assert_eq!(j["etaSecs"], 25.0);
        // Not sent when unknown.
        let probe = o.events.iter().find(|e| e.stage == Stage::Probe).unwrap();
        let j = serde_json::to_value(probe).unwrap();
        assert!(j.get("downloadedBytes").is_none() && j.get("etaSecs").is_none());
        assert_eq!(probe.message, "Reading the downloaded video");
    }

    #[test]
    fn fresh_info_from_load_skips_the_info_step() {
        let mut f = Fake {
            clips: 1,
            cached: Some(("Loaded title", Duration::from_millis(42_700))),
            ..Default::default()
        };
        let o = run_fake(&mut f);
        assert_eq!(o.last.stage, Stage::Done, "{:?}", o.last);
        assert_eq!(*f.info_calls.borrow(), 0, "no second look-up");
        let texts: Vec<&str> = o.activity.iter().map(|l| l.text.as_str()).collect();
        assert!(
            texts.contains(&"Using the video info from when you loaded it (42 s ago)"),
            "{texts:#?}"
        );
        assert!(!texts.contains(&"[debug] fake"), "{texts:#?}");
        // The cached title names the output.
        assert!(o.last.outputs[0].contains("Loaded title"), "{:?}", o.last);
        // Nothing fresh: the job looks the video up itself, as before.
        let mut f = Fake {
            clips: 1,
            ..Default::default()
        };
        let o = run_fake(&mut f);
        assert_eq!(o.last.stage, Stage::Done, "{:?}", o.last);
        assert_eq!(*f.info_calls.borrow(), 1);
        assert!(!o
            .activity
            .iter()
            .any(|l| l.text.starts_with("Using the video info")));
    }

    #[test]
    fn job_activity_names_the_steps() {
        let mut f = Fake {
            clips: 3,
            ..Default::default()
        };
        let o = run_fake(&mut f);
        let texts: Vec<&str> = o.activity.iter().map(|l| l.text.as_str()).collect();
        assert!(
            texts[0].starts_with(
                "Job 3 started: one joined video, fade in, dissolves between clips (0.5 s)"
            ),
            "{texts:#?}"
        );
        assert!(
            texts.contains(&"[debug] fake"),
            "the pipeline's lines pass through"
        );
        assert!(
            texts
                .iter()
                .any(|t| t.starts_with("Downloaded video: 640x360, 30 fps, 1:00, with audio")),
            "{texts:#?}"
        );
        assert_eq!(texts.iter().filter(|t| t.starts_with("Saved ")).count(), 3);
        assert_eq!(*texts.last().unwrap(), "Done: 3 files saved.");
    }

    #[test]
    fn tool_errors_keep_the_output_in_details_and_log() {
        struct Slow(Fake);
        impl Pipeline for Slow {
            fn validate_url(&self, u: &str) -> Result<VideoUrl, JobError> {
                self.0.validate_url(u)
            }
            fn fetch_info(
                &self,
                _: &VideoUrl,
                _: &Arc<AtomicBool>,
                _: &mut dyn FnMut(ActivityLine),
            ) -> Result<VideoInfo, JobError> {
                let tail: String = (1..=40).map(|i| format!("[debug] step {i}\n")).collect();
                Err(DlError::Timeout(
                    "yt-dlp timed out while getting the video info: no answer after 180 s.".into(),
                )
                .with_output(&tail)
                .into())
            }
            fn download(
                &self,
                u: &VideoUrl,
                w: &Path,
                c: &Arc<AtomicBool>,
                on: &mut dyn FnMut(DlProgress),
                a: &mut dyn FnMut(ActivityLine),
            ) -> Result<PathBuf, JobError> {
                self.0.download(u, w, c, on, a)
            }
            fn probe(
                &self,
                i: &Path,
                a: &mut dyn FnMut(ActivityLine),
            ) -> Result<MediaInfo, JobError> {
                self.0.probe(i, a)
            }
            fn parse_ranges(&self, t: &str, d: Duration) -> Result<Vec<TimeRange>, JobError> {
                self.0.parse_ranges(t, d)
            }
            fn validate_plan(&self, p: &EditPlan, i: &MediaInfo) -> Result<(), JobError> {
                self.0.validate_plan(p, i)
            }
            fn file_stem(&self, t: &str, i: &str) -> String {
                self.0.file_stem(t, i)
            }
            fn build_jobs(
                &self,
                a: &Path,
                b: &Path,
                c: &str,
                d: &EditPlan,
                e: &MediaInfo,
                f: &Path,
            ) -> Result<Vec<FfmpegJob>, JobError> {
                self.0.build_jobs(a, b, c, d, e, f)
            }
            fn run(
                &self,
                j: &FfmpegJob,
                c: &Arc<AtomicBool>,
                on: &mut dyn FnMut(f32, &str),
                a: &mut dyn FnMut(ActivityLine),
            ) -> Result<PathBuf, JobError> {
                self.0.run(j, c, on, a)
            }
        }
        let p = Slow(Fake::default());
        let temp = tempfile::tempdir().unwrap();
        let mut r = req();
        r.output_dir = temp.path().to_string_lossy().into_owned();
        let checked = check_request(&r).unwrap();
        let mut activity = vec![];
        let mut on_activity = |l: ActivityLine| activity.push(l);
        let mut env = JobEnv {
            id: 9,
            cancel: Arc::new(AtomicBool::new(false)),
            temp_parent: temp.path().to_path_buf(),
            emit: &mut |_| {},
            on_output: &mut |_| {},
            activity: &mut on_activity,
        };
        let last = run_job(&p, &checked, &mut env);
        assert_eq!(last.stage, Stage::Error);
        assert_eq!(
            last.message,
            "yt-dlp timed out while getting the video info: no answer after 180 s."
        );
        let d = last.details.unwrap();
        assert!(
            d.contains("[debug] step 1\n") && d.ends_with("[debug] step 40"),
            "{d}"
        );
        let errs: Vec<&ActivityLine> = activity
            .iter()
            .filter(|l| l.level == Level::Error)
            .collect();
        assert!(
            errs[0].text.starts_with("Failed: yt-dlp timed out"),
            "{activity:#?}"
        );
        let tool: Vec<&ActivityLine> = activity
            .iter()
            .filter(|l| l.source == Source::YtDlp)
            .collect();
        assert_eq!(tool.len(), 40);
        assert_eq!(tool[39].text, "[debug] step 40");
    }

    #[test]
    fn ffprobe_timeout_says_so() {
        let (m, d) = user_error(
            "ffprobe failed: timed out after 30 s while reading the downloaded video\nlast line",
        );
        assert_eq!(
            m,
            "ffprobe timed out after 30 s while reading the downloaded video (see the details)."
        );
        assert!(d.unwrap().ends_with("last line"));
        let (m, d) = tool_error("yt-dlp failed: x", &"y".repeat(20_000));
        assert_eq!(m, "yt-dlp failed: x");
        let d = d.unwrap();
        assert!(
            d.starts_with("yt-dlp failed: x\n\n…yyy") && d.chars().count() <= 8000,
            "{}",
            d.len()
        );
    }

    #[test]
    fn throttle_emits_on_a_new_step() {
        let mut t = Throttle::new(5.0);
        let e = |m: &str| ev(1, Stage::Process, 60.0, m);
        assert!(t.should_emit(&e("Cutting clip 1 of 2")));
        assert!(!t.should_emit(&e("Cutting clip 1 of 2")));
        assert!(t.should_emit(&e("Making the dissolve between clips 1 and 2")));
        let d = |m: &str| ev(1, Stage::Download, 10.0, m);
        assert!(t.should_emit(&d("Downloading video (1 of 2): 1 MB of 9 MB")));
        assert!(!t.should_emit(&d("Downloading video (1 of 2): 2 MB of 9 MB")));
        assert!(t.should_emit(&d("Downloading audio (2 of 2): 1 MB")));
        assert!(t.should_emit(&d("Merging video and audio into one file")));
    }

    #[test]
    fn clock_text() {
        assert_eq!(clock(Duration::from_millis(212_500)), "3:32.5");
        assert_eq!(clock(Duration::from_secs(3723)), "1:02:03");
    }

    #[test]
    fn check_writable_leaves_nothing() {
        let d = tempfile::tempdir().unwrap();
        check_writable(d.path()).unwrap();
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
        assert!(check_writable(&d.path().join("missing")).is_err());
    }

    #[test]
    fn disk_full_messages_say_which_folder() {
        let raw = JobError::Failed(
            "ERROR: unable to write data: [Errno 28] No space left on device".into(),
        );
        let JobError::Failed(m) = locate_disk_full(raw, true, Path::new("/tmp")) else {
            panic!()
        };
        assert!(
            m.starts_with("Not enough free disk space for the temporary files"),
            "{m}"
        );
        assert!(m.contains("(/tmp)"));
        // Shown as is (not replaced by the generic text), whether from here or cc-core.
        assert_eq!(user_error(&m).0, m);
        let core = cc_core::CoreError::DiskFull(
            "Not enough free disk space in the output folder (/o): its drive is full.".into(),
        );
        let JobError::Failed(m) = JobError::from(core) else {
            panic!()
        };
        assert_eq!(
            user_error(&m).0,
            "Not enough free disk space in the output folder (/o): its drive is full."
        );
        let JobError::Failed(m) = locate_disk_full(
            JobError::Failed("Disk quota exceeded".into()),
            false,
            Path::new("/o"),
        ) else {
            panic!()
        };
        assert!(
            m.starts_with("Not enough free disk space in the output folder (/o)"),
            "{m}"
        );
        assert_eq!(
            locate_disk_full(JobError::Failed("other".into()), false, Path::new("/o")),
            JobError::Failed("other".into())
        );
        // QA build 5: yt-dlp's errors now carry its output (JobError::Tool); they still say
        // which drive is full, and keep the output.
        let tool = JobError::Tool {
            message: "yt-dlp failed: [Errno 28] No space left on device".into(),
            output: "line a\nERROR: [Errno 28] No space left on device".into(),
        };
        let JobError::Tool { message, output } = locate_disk_full(tool, true, Path::new("/tmp"))
        else {
            panic!()
        };
        assert!(message.starts_with("Not enough free disk space for the temporary files"));
        assert!(output.starts_with("line a"));
        let (msg, details) = tool_error(&message, &output);
        assert_eq!(msg, message);
        assert!(details.unwrap().contains("line a"));
    }

    /// QA build 5: a tool that cannot be started was reported as "ClipCutter isn't allowed to
    /// write there. Choose another output folder" (from "Permission denied").
    #[test]
    fn a_tool_that_cannot_start_is_not_an_output_folder_problem() {
        for (raw, tool) in [
            (
                "io: could not start yt-dlp: Permission denied (os error 13)",
                "yt-dlp",
            ),
            (
                "io: could not start yt-dlp: Access is denied. (os error 5)",
                "yt-dlp",
            ),
            (
                "ffmpeg failed: could not start ffmpeg: No such file or directory (os error 2)",
                "ffmpeg",
            ),
            (
                "ffprobe failed: could not start ffprobe: Permission denied (os error 13)",
                "ffprobe",
            ),
        ] {
            let (msg, details) = user_error(raw);
            assert!(
                msg.starts_with(&format!("ClipCutter could not start {tool} ")),
                "{msg}"
            );
            assert!(!msg.contains("output folder"), "{msg}");
            assert_eq!(details.as_deref(), Some(raw));
        }
        assert_eq!(could_not_start("Clip 2 is too short."), None);
    }

    /// Security N4: the output folder is used exactly as given, never trimmed into another.
    #[test]
    fn output_dir_is_not_trimmed() {
        let mut r = req();
        r.output_dir = format!("{} ", r.output_dir);
        assert_eq!(
            check_request(&r).unwrap().output_dir,
            PathBuf::from(r.output_dir.clone())
        );
        r.output_dir = " /out".into();
        assert!(check_request(&r).unwrap_err().contains("full path"));
    }

    #[test]
    fn user_errors_are_short_and_plain() {
        let cases = [
            ("ffmpeg failed: [out#0/mp4 @ 0x1] Error writing trailer: No space left on device", "drive is full"),
            ("ffmpeg failed: Error opening output /x.mp4: Permission denied", "isn't allowed"),
            ("Can't write to the output folder: Access is denied. (os error 5)", "isn't allowed"),
            ("Can't write to the output folder: Read-only file system (os error 30)", "read-only"),
            (
                "ffmpeg failed: [av1 @ 0x7f] Your platform doesn't support hardware accelerated AV1 decoding.\n[av1 @ 0x7f] Failed to get pixel format.",
                "AV1",
            ),
        ];
        for (raw, want) in cases {
            let (msg, details) = user_error(raw);
            assert!(msg.contains(want), "{raw} -> {msg}");
            assert_eq!(details.as_deref(), Some(raw));
        }
        // Unknown short errors pass through unchanged.
        assert_eq!(
            user_error("Clip 2 is too short."),
            ("Clip 2 is too short.".into(), None)
        );
        // Long ones are capped, with the full text as details.
        let long = format!("Something odd: {}", "x".repeat(2000));
        let (msg, details) = user_error(&long);
        assert!(msg.chars().count() <= MAX_MESSAGE_CHARS && msg.ends_with('…'));
        assert_eq!(details.unwrap(), long);
        let multi = "Something odd: line one\n line two";
        assert_eq!(user_error(multi).0, "Something odd: line one line two");
    }

    /// QA: a failed joined edit showed ffmpeg's raw text ("[Parsed_xfade_0 @ 0x...] First
    /// input link main frame rate ...") as the message. Every error carrying ffmpeg's or
    /// ffprobe's own output gets a plain sentence; the raw text goes to the details.
    #[test]
    fn tool_output_goes_to_details() {
        let ffmpeg_errors = [
            CoreError::Ffmpeg(
                "[Parsed_xfade_0 @ 0x7f] First input link main frame rate (60/1) do not match \
                 the corresponding second input link xfade frame rate (30/1)\n\
                 [fc#0 @ 0x7f] Error reinitializing filters!"
                    .into(),
            ),
            CoreError::Ffmpeg(
                "Nothing was written into output file, because at least one of its streams \
                 received no packets."
                    .into(),
            ),
            CoreError::Ffmpeg("short".into()),
            // "could not start ffmpeg": see a_tool_that_cannot_start_is_not_an_output_folder_problem.
        ];
        for e in ffmpeg_errors {
            let JobError::Failed(raw) = JobError::from(e) else {
                panic!("not a failure")
            };
            let (msg, details) = user_error(&raw);
            assert_eq!(
                msg,
                "Processing the video failed: ffmpeg stopped with an error (see the details)."
            );
            assert_eq!(details.as_deref(), Some(raw.as_str()));
        }
        let JobError::Failed(raw) = JobError::from(CoreError::Probe("Invalid data".into())) else {
            panic!("not a failure")
        };
        let (msg, details) = user_error(&raw);
        assert!(
            msg.starts_with("The downloaded video could not be read"),
            "{msg}"
        );
        assert_eq!(details.as_deref(), Some("ffprobe failed: Invalid data"));
        // Our own plain sentences (cc-core's Io errors) are shown as they are.
        let JobError::Failed(raw) =
            JobError::from(CoreError::Io("Cannot write a temporary file: x".into()))
        else {
            panic!("not a failure")
        };
        assert_eq!(user_error(&raw), (raw.clone(), None));
    }

    #[test]
    fn error_event_carries_details() {
        let mut f = Fake {
            clips: 1,
            fail_at: Some("probe"),
            ..Default::default()
        };
        let o = run_fake(&mut f);
        assert_eq!(o.last.message, "probe broke");
        let json = serde_json::to_value(&o.last).unwrap();
        assert!(json.get("details").is_none(), "no details key when empty");
    }

    #[test]
    fn error_mapping() {
        assert_eq!(JobError::from(CoreError::Cancelled), JobError::Cancelled);
        assert_eq!(JobError::from(DlError::Cancelled), JobError::Cancelled);
        assert_eq!(
            JobError::from(CoreError::Ffmpeg("boom".into())),
            JobError::Failed("ffmpeg failed: boom".into())
        );
        assert_eq!(
            JobError::from(DlError::BadUrl("not youtube".into())),
            JobError::Failed("not youtube".into())
        );
    }
}
