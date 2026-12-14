//! Job request validation, the one-job-at-a-time slot, progress events and the
//! job runner state machine. The runner talks to the outside world only through
//! the [`Pipeline`] trait so it can be tested without yt-dlp or ffmpeg.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cc_core::{CoreError, EditPlan, FfmpegJob, MediaInfo, OutputMode, TimeRange, Transitions};
use cc_download::{DlError, VideoInfo, VideoUrl};
use serde::{Deserialize, Serialize};

pub const MAX_URL_LEN: usize = 2048;
pub const MAX_RANGES_TEXT_LEN: usize = 20_000;
pub const MIN_DISSOLVE: f64 = 0.1;
pub const MAX_DISSOLVE: f64 = 5.0;
pub const DEFAULT_DISSOLVE: f64 = 0.5;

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
}

/// A request that passed the checks that need no external tool.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckedRequest {
    pub url: String,
    pub ranges_text: String,
    pub mode: OutputMode,
    pub transitions: Transitions,
    pub output_dir: PathBuf,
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
    let out = req.output_dir.trim();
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
    })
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

/// Cuts down the number of events: emit when the stage or clip changes, the
/// percent moves by at least `step`, or the event is final.
pub struct Throttle {
    step: f64,
    last: Option<(Stage, Option<u32>, f64)>,
}

impl Throttle {
    pub fn new(step: f64) -> Self {
        Self { step, last: None }
    }

    pub fn should_emit(&mut self, ev: &ProgressEvent) -> bool {
        let emit = match self.last {
            None => true,
            Some((stage, clip, pct)) => {
                ev.stage.is_final()
                    || stage != ev.stage
                    || clip != ev.clip
                    || (ev.percent - pct).abs() >= self.step
            }
        };
        if emit {
            self.last = Some((ev.stage, ev.clip, ev.percent));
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
        match e {
            DlError::Cancelled => JobError::Cancelled,
            e => JobError::Failed(e.to_string()),
        }
    }
}

/// The external steps of a job. The real implementation calls cc-download and cc-core.
pub trait Pipeline {
    fn validate_url(&self, url: &str) -> Result<VideoUrl, JobError>;
    fn fetch_info(&self, url: &VideoUrl, cancel: &Arc<AtomicBool>) -> Result<VideoInfo, JobError>;
    fn download(
        &self,
        url: &VideoUrl,
        work_dir: &Path,
        cancel: &Arc<AtomicBool>,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<PathBuf, JobError>;
    fn probe(&self, input: &Path) -> Result<MediaInfo, JobError>;
    fn parse_ranges(&self, text: &str, duration: Duration) -> Result<Vec<TimeRange>, JobError>;
    fn validate_plan(&self, plan: &EditPlan, info: &MediaInfo) -> Result<(), JobError>;
    fn file_stem(&self, title: &str, id: &str) -> String;
    fn build_jobs(
        &self,
        input: &Path,
        out_dir: &Path,
        stem: &str,
        plan: &EditPlan,
        info: &MediaInfo,
    ) -> Result<Vec<FfmpegJob>, JobError>;
    fn run(
        &self,
        job: &FfmpegJob,
        cancel: &Arc<AtomicBool>,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<(), JobError>;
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
    }
}

fn check_cancel(c: &AtomicBool) -> Result<(), JobError> {
    if c.load(Ordering::SeqCst) {
        Err(JobError::Cancelled)
    } else {
        Ok(())
    }
}

/// Run one job to the end and return the final event (done / error / cancelled),
/// which the caller emits after releasing the job slot. Non-final events go
/// through `env.emit`. The work folder is always removed before returning.
pub fn run_job(p: &dyn Pipeline, req: &CheckedRequest, env: &mut JobEnv) -> ProgressEvent {
    let id = env.id;
    let mut outputs: Vec<PathBuf> = Vec::new();
    let mut work: Option<tempfile::TempDir> = None;
    let res = run_steps(p, req, env, &mut work, &mut outputs);
    let cleanup = work.map(|w| {
        let path = w.path().to_path_buf();
        w.close().or_else(|_| std::fs::remove_dir_all(&path))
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
        Err(JobError::Failed(m)) => ev(id, Stage::Error, 0.0, m),
    };
    if let Some(Err(e)) = cleanup {
        if last.stage == Stage::Done {
            last.message
                .push_str(&format!(" (Could not remove the temporary folder: {e})"));
        }
    }
    last.outputs = outs;
    last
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

    send(ev(id, Stage::Info, 0.0, "Getting video info…"), env.emit);
    let url = p.validate_url(&req.url)?;
    let info = p.fetch_info(&url, &cancel)?;
    check_cancel(&cancel)?;

    std::fs::create_dir_all(&req.output_dir)
        .map_err(|e| JobError::Failed(format!("Cannot create the output folder: {e}")))?;
    let dir = crate::paths::private_work_dir(&env.temp_parent)
        .map_err(|e| JobError::Failed(format!("Cannot create a temporary folder: {e}")))?;
    let work_path = dir.path().to_path_buf();
    *work = Some(dir);

    send(ev(id, Stage::Download, 0.0, "Downloading…"), env.emit);
    let input = {
        let emit = &mut *env.emit;
        let mut on = |f: f32| {
            let pct = download_percent(f);
            send(
                ev(
                    id,
                    Stage::Download,
                    pct,
                    format!("Downloading… {:.0}%", pct * 2.0),
                ),
                emit,
            );
        };
        p.download(&url, &work_path, &cancel, &mut on)?
    };
    check_cancel(&cancel)?;

    send(ev(id, Stage::Probe, 50.0, "Reading the video…"), env.emit);
    let media = p.probe(&input)?;
    check_cancel(&cancel)?;

    let ranges = p.parse_ranges(&req.ranges_text, media.duration)?;
    let plan = make_plan(req, ranges);
    p.validate_plan(&plan, &media)?;
    let stem = p.file_stem(&info.title, &info.id);
    let jobs = p.build_jobs(&input, &req.output_dir, &stem, &plan, &media)?;
    let n = jobs.len();
    for (i, job) in jobs.iter().enumerate() {
        check_cancel(&cancel)?;
        let clip = Some(i as u32 + 1);
        let count = Some(n as u32);
        let label = if n == 1 {
            "Processing…".to_string()
        } else {
            format!("Processing clip {} of {n}…", i + 1)
        };
        let mk = |pct: f64| ProgressEvent {
            clip,
            clip_count: count,
            ..ev(id, Stage::Process, pct, label.clone())
        };
        send(mk(process_percent(i, n, 0.0)), env.emit);
        {
            let emit = &mut *env.emit;
            let mut on = |f: f32| send(mk(process_percent(i, n, f)), emit);
            p.run(job, &cancel, &mut on)?;
        }
        (env.on_output)(&job.output);
        outputs.push(job.output.clone());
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
        assert_eq!(c.transitions.duration, Duration::from_millis(500));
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
        clips: usize,
        work_dirs: RefCell<Vec<PathBuf>>,
        plan: RefCell<Option<EditPlan>>,
        out_dir: PathBuf,
    }

    impl Fake {
        fn step(&self, name: &'static str, cancel: &Arc<AtomicBool>) -> Result<(), JobError> {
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
        fn fetch_info(&self, url: &VideoUrl, c: &Arc<AtomicBool>) -> Result<VideoInfo, JobError> {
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
            on: &mut dyn FnMut(f32),
        ) -> Result<PathBuf, JobError> {
            assert!(work.is_dir());
            self.work_dirs.borrow_mut().push(work.to_path_buf());
            let f = work.join(format!("{}.mp4", url.id));
            std::fs::write(&f, b"video").unwrap();
            for i in 0..=100 {
                on(i as f32 / 100.0);
            }
            self.step("download", c)?;
            Ok(f)
        }
        fn probe(&self, input: &Path) -> Result<MediaInfo, JobError> {
            assert!(input.exists());
            self.step("probe", &Arc::new(AtomicBool::new(false)))?;
            Ok(MediaInfo {
                duration: Duration::from_secs(60),
                has_audio: true,
                width: 640,
                height: 360,
                fps: (30, 1),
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
        ) -> Result<Vec<FfmpegJob>, JobError> {
            self.step("build", &Arc::new(AtomicBool::new(false)))?;
            Ok((1..=self.clips)
                .map(|i| FfmpegJob {
                    args: vec![],
                    output: out.join(format!("{stem} - clip {i:02}.mp4")),
                    expected_duration: Duration::from_secs(10),
                })
                .collect())
        }
        fn run(
            &self,
            job: &FfmpegJob,
            c: &Arc<AtomicBool>,
            on: &mut dyn FnMut(f32),
        ) -> Result<(), JobError> {
            on(0.5);
            on(1.0);
            if job.output.to_string_lossy().contains("clip 02") {
                self.step("run2", c)?;
            }
            Ok(())
        }
    }

    struct Outcome {
        events: Vec<ProgressEvent>,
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
        let mut env = JobEnv {
            id: 3,
            cancel: Arc::new(AtomicBool::new(false)),
            temp_parent: temp_parent.path().to_path_buf(),
            emit: &mut emit,
            on_output: &mut on_output,
        };
        let last = run_job(&*fake, &checked, &mut env);
        Outcome {
            events,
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
        assert!(proc.iter().any(|e| e.message == "Processing clip 2 of 3…"));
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
