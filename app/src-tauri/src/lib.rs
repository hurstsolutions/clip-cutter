//! ClipCutter Tauri app: commands, the job thread and events to the UI.
use cc_job::pipeline;
pub use cc_job::{job, paths};

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use cc_core::activity::{elapsed_text, ActivityLine, Level, Source};
use cc_job::activity::{failure_lines, ActivityEvent, ACTIVITY_EVENT};
use cc_job::log::{LogFile, READ_TAIL_BYTES};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

use job::{JobRequest, JobSlot, RangesCheck, VideoInfoDto};
use paths::OutputRegistry;
use pipeline::{Sidecars, ToolPipeline};
use state::{ExitControl, ExitDecision, OutputDirs, ToolCache, UpdateCheck, UpdateCheckCache};

mod diag;
mod preview;
mod state;

pub const PROGRESS_EVENT: &str = "job-progress";
/// Progress of the preview download for the "Pick on video" tab.
pub const PREVIEW_PROGRESS_EVENT: &str = "preview-progress";

/// Placeholder length for a syntax-only range check when the real length is
/// not known yet (before the download, or when yt-dlp reports none): `end`
/// resolves to it. The job checks the ranges again against the downloaded video.
const UNKNOWN_LENGTH: std::time::Duration = std::time::Duration::from_secs(100 * 3600);

#[derive(Default)]
struct AppState {
    slot: Arc<JobSlot>,
    outputs: Arc<OutputRegistry>,
    output_dirs: OutputDirs,
    tools: ToolCache,
    /// The last "is a newer yt-dlp out?" answer (check_ytdlp_update).
    update_check: UpdateCheckCache,
    exit: ExitControl,
    /// Held while yt-dlp is updated, while the sidecars are located (which can
    /// rewrite the updatable yt-dlp copy) and while start_job reserves the slot.
    updating: Mutex<()>,
    /// `<app log dir>/clipcutter.log`, set at startup.
    log: OnceLock<Arc<LogFile>>,
    /// yt-dlp's JSON from `video_info` (and from a job's own look-up), so a job asks YouTube
    /// about its video once. Removed at exit.
    info_cache: Arc<cc_download::InfoCache>,
    /// The small copy for the "Pick on video" tab (one video at a time). Removed at exit.
    preview: Arc<cc_download::PreviewStore>,
    /// The preview download that runs, if any: a job, an update or a look-up stops it first.
    preview_run: Arc<preview::PreviewSlot>,
    /// Running `video_info` look-ups; a preview does not start while one runs.
    lookups: std::sync::atomic::AtomicUsize,
}

/// Send one activity line to the UI (`activity` event) and append it to the log file.
fn activity(app: &AppHandle, job_id: Option<u64>, line: ActivityLine) {
    let ev = ActivityEvent::new(job_id, line);
    if let Some(log) = app.state::<AppState>().log.get() {
        log.append(&ev.log_line());
    }
    let _ = app.emit(ACTIVITY_EVENT, ev);
}

fn app_line(app: &AppHandle, level: Level, text: impl Into<String>) {
    activity(app, None, ActivityLine::new(level, Source::App, text));
}

/// Log a failure outside a job: the message, then the tool's last lines (if any).
fn log_failure(app: &AppHandle, message: &str, output: Option<&str>) {
    for l in failure_lines(message, output, Source::YtDlp) {
        activity(app, None, l);
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolVersions {
    yt_dlp: Option<String>,
    /// Why `yt_dlp` is missing: "notResponding" (it timed out), "notWorking" (it ran and
    /// failed), or none (not found).
    yt_dlp_problem: Option<&'static str>,
    /// The app runs an updated yt-dlp (so "Use the bundled yt-dlp" can go back).
    yt_dlp_updated: bool,
    ffmpeg: Option<String>,
}

/// Whether `ytdlp` is the active version folder and that came from "Update yt-dlp".
fn runs_updated_ytdlp(app: &AppHandle, ytdlp: &std::path::Path) -> bool {
    app.path()
        .app_data_dir()
        .ok()
        .and_then(|d| cc_download::active_ytdlp(&d))
        .is_some_and(|a| a.origin == cc_download::Origin::Update && a.launcher == ytdlp)
}

/// The footer's word for a yt-dlp that gave no version.
fn ytdlp_problem(e: &cc_download::DlError) -> Option<&'static str> {
    match e.base() {
        cc_download::DlError::Timeout(_) => Some("notResponding"),
        // "could not start yt-dlp: ..." (missing file): plain "not found".
        cc_download::DlError::Io(m) if m.starts_with("could not start") => None,
        _ => Some("notWorking"),
    }
}

/// Tauri's resource folder (`Contents/Resources` on macOS, the install folder on
/// Windows, `/usr/lib/ClipCutter` on Linux); the executable's folder if it is unknown.
fn resource_dir(app: &AppHandle, exe_dir: &std::path::Path) -> PathBuf {
    app.path()
        .resource_dir()
        .unwrap_or_else(|_| exe_dir.to_path_buf())
}

fn locate_sidecars(app: &AppHandle) -> Result<Sidecars, String> {
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("cannot find the app data folder: {e}"))?;
    app_line(app, Level::Info, "Preparing the bundled tools");
    let started = std::time::Instant::now();
    let exe_dir = paths::exe_dir()?;
    let resource_dir = resource_dir(app, &exe_dir);
    let r = Sidecars::locate(&exe_dir, &resource_dir, &data_dir);
    match &r {
        Ok(t) => app_line(
            app,
            Level::Info,
            format!(
                "Bundled tools ready in {} (yt-dlp: {}{}; deno: {})",
                elapsed_text(started.elapsed()),
                t.ytdlp.display(),
                match &t.ytdlp_problem {
                    None => String::new(),
                    Some(e) => format!(", the bundled copy because the version folder failed: {e}"),
                },
                if t.deno.is_some() {
                    "yes"
                } else {
                    "not bundled"
                }
            ),
        ),
        Err(e) => log_failure(app, e, None),
    }
    r
}

/// yt-dlp could not even be started (the copy was deleted, or an antivirus blocks it): forget
/// the located tools, so the next try locates them again (and copies yt-dlp again if needed)
/// instead of failing the same way until the app is restarted.
fn forget_tools_if_unstartable(app: &AppHandle, error_text: &str) {
    if error_text.contains("could not start yt-dlp") {
        app.state::<AppState>().tools.invalidate();
    }
}

/// The sidecars, located on first use (normally already at startup). Blocks
/// while a yt-dlp update runs if they are not cached yet: call it off the main thread.
fn sidecars(app: &AppHandle) -> Result<Sidecars, String> {
    let st = app.state::<AppState>();
    if let Some(t) = st.tools.cached() {
        return Ok(t);
    }
    let guard = st.updating.lock().unwrap_or_else(|e| e.into_inner());
    st.tools.get_or_locate(&guard, || locate_sidecars(app))
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn video_info(app: AppHandle, url: String) -> Result<VideoInfoDto, String> {
    let url = cc_download::validate_url(&url).map_err(|e| e.to_string())?;
    blocking(move || {
        let st = app.state::<AppState>();
        st.lookups.fetch_add(1, Ordering::SeqCst);
        let _done = Lookup(&st.lookups);
        // One yt-dlp at a time: a preview still loading (for the previous link) stops first.
        st.preview_run.stop_and_wait(preview::STOP_WAIT);
        let tools = sidecars(&app)?;
        let never = Arc::new(AtomicBool::new(false));
        let cache = st.info_cache.clone();
        let mut sink = |l: ActivityLine| activity(&app, None, l);
        ToolPipeline::fetch_and_keep(&tools, Some(&cache), &url, &never, &mut sink)
            .map(|v| job::video_info_dto(&v))
            .map_err(|e| {
                let msg = e.to_string();
                log_failure(&app, &msg, e.output());
                forget_tools_if_unstartable(&app, &msg);
                msg
            })
    })
    .await?
}

/// Counts a running look-up until dropped.
struct Lookup<'a>(&'a std::sync::atomic::AtomicUsize);

impl Drop for Lookup<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PreviewDto {
    video_id: String,
    /// Absolute path of the preview file; the webview plays it through the asset protocol,
    /// whose scope holds exactly this file.
    path: String,
    bytes: u64,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct PreviewProgress {
    video_id: String,
    percent: f64,
    message: String,
}

/// Let the webview play `file` (and nothing else is added): only the preview file the store
/// recorded, checked again here.
fn serve_preview(app: &AppHandle, file: &cc_download::PreviewFile) -> Result<PreviewDto, String> {
    let st = app.state::<AppState>();
    let path = st
        .preview
        .served(&file.path)
        .ok_or_else(|| "The preview file is not there any more.".to_string())?;
    app.asset_protocol_scope()
        .allow_file(&path)
        .map_err(|e| format!("Could not open the preview: {e}"))?;
    Ok(PreviewDto {
        video_id: file.id.clone(),
        path: path.to_string_lossy().into_owned(),
        bytes: file.bytes,
    })
}

/// Download (or reuse) the small preview for the "Pick on video" tab. Refused while a job,
/// a yt-dlp update or a look-up runs; a job that starts stops it (the UI asks again later).
#[tauri::command]
async fn preview_video(app: AppHandle, url: String) -> Result<PreviewDto, String> {
    let url = cc_download::validate_url(&url).map_err(|e| e.to_string())?;
    blocking(move || {
        let st = app.state::<AppState>();
        if let Some(f) = st.preview.get(&url.id) {
            return serve_preview(&app, &f);
        }
        // start_job and update_ytdlp hold this lock while they reserve their slot, so neither
        // can start between these checks and the preview's reservation.
        let (tools, run) = {
            let guard = st
                .updating
                .try_lock()
                .map_err(|_| "Wait for the yt-dlp update to finish.".to_string())?;
            if st.slot.is_busy() {
                return Err(PREVIEW_WAITS_FOR_JOB.into());
            }
            if st.lookups.load(Ordering::SeqCst) > 0 {
                return Err("Wait for the video info to load.".into());
            }
            let tools = st.tools.get_or_locate(&guard, || locate_sidecars(&app))?;
            (tools, st.preview_run.try_start()?)
        };
        let saved = st.info_cache.get(&url);
        if let Some(c) = &saved {
            app_line(
                &app,
                Level::Info,
                format!(
                    "Using the video info from when you loaded it ({} ago) for the preview",
                    elapsed_text(c.age)
                ),
            );
        }
        let dir = st
            .preview
            .prepare()
            .map_err(|e| format!("Could not make the preview folder: {e}"))?;
        let id = url.id.clone();
        let emitter = app.clone();
        let mut on_progress = |p: cc_download::DlProgress| {
            let _ = emitter.emit(
                PREVIEW_PROGRESS_EVENT,
                PreviewProgress {
                    video_id: id.clone(),
                    percent: f64::from(p.fraction.clamp(0.0, 1.0)) * 100.0,
                    message: p.describe(),
                },
            );
        };
        let mut sink = |l: ActivityLine| activity(&app, None, l);
        let r = cc_download::download_preview(
            &tools.ytdlp,
            &tools.ffmpeg,
            tools.deno.as_deref(),
            &url,
            saved.as_ref().map(|c| c.json.as_str()),
            saved.as_ref().and_then(|c| c.info.duration),
            &dir,
            cc_download::PreviewLimits::default(),
            &run.cancel,
            &mut on_progress,
            &mut sink,
        );
        drop(run);
        match r {
            Ok(path) => {
                let f = st.preview.keep(&url.id, &path).map_err(|e| e.to_string())?;
                serve_preview(&app, &f)
            }
            Err(cc_download::DlError::Cancelled) => {
                app_line(&app, Level::Info, "The preview download was stopped");
                Err(PREVIEW_STOPPED.into())
            }
            Err(e) => {
                let msg = e.to_string();
                if !matches!(e, cc_download::DlError::TooBig(_)) {
                    log_failure(&app, &msg, e.output());
                    forget_tools_if_unstartable(&app, &msg);
                }
                Err(msg)
            }
        }
    })
    .await?
}

const PREVIEW_WAITS_FOR_JOB: &str = "The preview loads after Download & cut is done.";
const PREVIEW_STOPPED: &str = "The preview download was stopped.";

/// Stop a preview download and delete the preview (the link changed, or the tab was left
/// unused for a while).
#[tauri::command]
async fn discard_preview(app: AppHandle) -> Result<(), String> {
    blocking(move || {
        let st = app.state::<AppState>();
        st.preview_run.stop_and_wait(preview::STOP_WAIT);
        st.preview.clear();
    })
    .await
}

/// Ranges against the video length; with an unknown length (`durationSecs`
/// 0 or missing from yt-dlp) only the syntax is checked.
fn ranges_for(text: &str, duration_secs: f64) -> RangesCheck {
    if text.len() > job::MAX_RANGES_TEXT_LEN {
        return RangesCheck {
            ok: false,
            ranges: vec![],
            error: Some("The ranges text is too long.".into()),
        };
    }
    let duration = job::duration_from_secs(duration_secs).unwrap_or(UNKNOWN_LENGTH);
    job::ranges_check(cc_core::parse_ranges(text, Some(duration)))
}

#[tauri::command]
fn check_ranges(text: String, duration_secs: f64) -> RangesCheck {
    ranges_for(&text, duration_secs)
}

#[tauri::command]
fn start_job(
    app: AppHandle,
    state: State<'_, AppState>,
    request: JobRequest,
) -> Result<u64, String> {
    state.output_dirs.check(&request.output_dir)?;
    let mut checked = job::check_request(&request)?;
    // Use the exact allowlisted path string (belt and braces: check_request no
    // longer trims), so a picked folder whose name ends in a space is the one written to.
    checked.output_dir = PathBuf::from(&request.output_dir);
    // Fail fast on things the user can fix before anything is downloaded.
    cc_download::validate_url(&checked.url).map_err(|e| e.to_string())?;
    // Syntax check only: the real length is not known yet.
    cc_core::parse_ranges(&checked.ranges_text, Some(UNKNOWN_LENGTH)).map_err(|e| e.to_string())?;

    let no_update = state
        .updating
        .try_lock()
        .map_err(|_| "Wait for the yt-dlp update to finish.".to_string())?;
    let tools = state
        .tools
        .get_or_locate(&no_update, || locate_sidecars(&app))?;
    let (id, cancel) = state.slot.try_start()?;
    state.exit.job_started(id);
    drop(no_update);
    // So the next start's sweep also looks in this folder if the job is cut short.
    if let Ok(data) = app.path().app_data_dir() {
        let _ = cc_job::recent::remember_output_dir(&data, &checked.output_dir);
    }
    let slot = state.slot.clone();
    let outputs = state.outputs.clone();
    let info_cache = state.info_cache.clone();
    // A real job comes first: stop a preview download now (its thread is told at once).
    state.preview_run.cancel();
    let preview_run = state.preview_run.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("clipcutter-job-{id}"))
        .spawn(move || {
            let emitter = app.clone();
            // One yt-dlp at a time: wait until the stopped preview's yt-dlp has exited.
            if !preview_run.stop_and_wait(preview::STOP_WAIT) {
                activity(
                    &emitter,
                    Some(id),
                    ActivityLine::new(
                        Level::Warn,
                        Source::App,
                        "The preview download did not stop in time; starting anyway",
                    ),
                );
            }
            state::run_guarded(
                &slot,
                id,
                || {
                    let pipeline = ToolPipeline {
                        tools,
                        info_cache: Some(info_cache),
                    };
                    let mut emit = |e: job::ProgressEvent| {
                        let _ = emitter.emit(PROGRESS_EVENT, e);
                    };
                    let mut on_output = |p: &std::path::Path| outputs.add(p);
                    let mut on_activity = |l: ActivityLine| activity(&emitter, Some(id), l);
                    let mut env = job::JobEnv {
                        id,
                        cancel,
                        temp_parent: std::env::temp_dir(),
                        emit: &mut emit,
                        on_output: &mut on_output,
                        activity: &mut on_activity,
                    };
                    job::run_job(&pipeline, &checked, &mut env)
                },
                |last| {
                    if last.stage == job::Stage::Error {
                        forget_tools_if_unstartable(&app, last.details.as_deref().unwrap_or(""));
                    }
                    let _ = app.emit(PROGRESS_EVENT, last);
                },
            );
        });
    if let Err(e) = spawned {
        state.slot.finish(id);
        return Err(format!("Could not start the job: {e}"));
    }
    Ok(id)
}

#[tauri::command]
fn cancel_job(state: State<'_, AppState>, job_id: u64) {
    state.slot.cancel(job_id);
}

fn default_dir(app: &AppHandle) -> Option<PathBuf> {
    let p = app.path();
    paths::default_output_dir(p.video_dir().ok(), p.home_dir().ok())
}

/// How old leftovers of an interrupted job (work folders in temp, hidden part
/// files in the output folder) must be before the startup sweep removes them.
const SWEEP_OLDER_THAN: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// Remove what a crashed or killed run left behind: in the temp folder, the default output
/// folder and the last output folders jobs wrote to. Runs on its own thread at startup.
fn sweep_stale_files(app: &AppHandle) {
    let mut output_dirs: Vec<PathBuf> = default_dir(app).into_iter().collect();
    if let Ok(data) = app.path().app_data_dir() {
        for d in cc_job::recent::recent_output_dirs(&data) {
            if !output_dirs.contains(&d) {
                output_dirs.push(d);
            }
        }
    }
    let _ = cc_job::sweep_stale(&std::env::temp_dir(), &output_dirs, SWEEP_OLDER_THAN);
}

#[tauri::command]
fn default_output_dir(app: AppHandle) -> Result<String, String> {
    let dir = default_dir(&app)
        .map(|d| d.to_string_lossy().into_owned())
        .ok_or_else(|| "Cannot find your Videos folder.".to_string())?;
    app.state::<AppState>().output_dirs.allow(&dir);
    Ok(dir)
}

#[tauri::command]
async fn pick_output_dir(app: AppHandle) -> Result<Option<String>, String> {
    // Async commands run off the main thread, where a blocking dialog is allowed.
    let picked = app
        .dialog()
        .file()
        .set_title("Choose output folder")
        .blocking_pick_folder();
    match picked {
        None => Ok(None),
        Some(fp) => {
            let dir = fp
                .into_path()
                .map(|p| p.to_string_lossy().into_owned())
                .map_err(|e| e.to_string())?;
            app.state::<AppState>().output_dirs.allow(&dir);
            Ok(Some(dir))
        }
    }
}

#[tauri::command]
fn reveal_output(state: State<'_, AppState>, path: String) -> Result<(), String> {
    let p: PathBuf = state
        .outputs
        .lookup(&path)
        .ok_or_else(|| "Only files ClipCutter saved can be shown.".to_string())?;
    tauri_plugin_opener::reveal_item_in_dir(p).map_err(|e| e.to_string())
}

#[tauri::command]
async fn tool_versions(app: AppHandle) -> Result<ToolVersions, String> {
    blocking(move || {
        let tools = sidecars(&app)?;
        let st = app.state::<AppState>();
        let mut problem = None;
        let yt_dlp = st.tools.ytdlp_version(|| {
            cc_download::ytdlp_version(&tools.ytdlp)
                .map_err(|e| problem = ytdlp_problem(&e))
                .ok()
        });
        Ok(ToolVersions {
            yt_dlp,
            yt_dlp_problem: problem,
            yt_dlp_updated: runs_updated_ytdlp(&app, &tools.ytdlp),
            ffmpeg: st
                .tools
                .ffmpeg_version(|| pipeline::ffmpeg_version(&tools.ffmpeg)),
        })
    })
    .await?
}

/// The version of the yt-dlp copy the app runs (remembered after the first read).
fn current_ytdlp_version(app: &AppHandle, tools: &Sidecars) -> Option<String> {
    app.state::<AppState>()
        .tools
        .ytdlp_version(|| cc_download::ytdlp_version(&tools.ytdlp).ok())
}

/// Ask GitHub which yt-dlp is the latest, and log what came of it.
fn ask_github(app: &AppHandle, current: Option<String>, updatable: bool) -> UpdateCheck {
    app_line(app, Level::Info, "Checking for a newer yt-dlp");
    let latest = cc_download::latest_ytdlp_version().map_err(|e| e.to_string());
    let c = UpdateCheck::evaluate(current, latest, updatable, cc_job::activity::now_ms());
    let have = c.current.as_deref().unwrap_or("an unknown version");
    let (level, text) = match (&c.latest, &c.error) {
        (None, e) => (
            Level::Warn,
            format!(
                "Could not check for a yt-dlp update: {}",
                e.as_deref().unwrap_or("no answer")
            ),
        ),
        (Some(l), _) if c.update_available => (
            Level::Info,
            format!("yt-dlp {l} is available (you have {have})"),
        ),
        (Some(l), Some(e)) => (
            Level::Warn,
            format!("yt-dlp {l} is the latest release (you have {have}), but {e}"),
        ),
        (Some(l), None) if c.current.as_deref() == Some(l.as_str()) => {
            (Level::Info, format!("yt-dlp {l} is the latest"))
        }
        // A nightly or otherwise newer copy.
        (Some(l), None) => (
            Level::Info,
            format!("yt-dlp {l} is the latest release (you have {have})"),
        ),
    };
    app_line(app, level, text);
    c
}

/// Is a newer yt-dlp out? Asks GitHub at most every 6 hours (30 minutes after a failure);
/// a cached answer is reused only for the same yt-dlp version.
#[tauri::command]
async fn check_ytdlp_update(app: AppHandle) -> Result<UpdateCheck, String> {
    blocking(move || {
        let st = app.state::<AppState>();
        // Never run the copy (for its version) while it is being updated or replaced.
        let (tools, current) = {
            let Ok(guard) = st.updating.try_lock() else {
                return st
                    .update_check
                    .last()
                    .ok_or_else(|| "yt-dlp is being updated or prepared right now.".to_string());
            };
            let tools = st.tools.get_or_locate(&guard, || locate_sidecars(&app))?;
            let current = current_ytdlp_version(&app, &tools);
            (tools, current)
        };
        Ok(st
            .update_check
            .get_or_check(current.as_deref(), std::time::Instant::now, || {
                ask_github(&app, current.clone(), tools.ytdlp_updatable)
            }))
    })
    .await?
}

#[tauri::command]
async fn update_ytdlp(app: AppHandle) -> Result<String, String> {
    blocking(move || {
        let st = app.state::<AppState>();
        // start_job holds this lock while it reserves the job slot, so the two cannot race;
        // locating the sidecars (which may rewrite the yt-dlp copy) holds it too.
        let refuse = |msg: &str| {
            log_failure(&app, msg, None);
            Err(msg.to_string())
        };
        let Ok(guard) = st.updating.try_lock() else {
            return refuse("An update is already running.");
        };
        if st.slot.is_busy() {
            return refuse("Wait for the current job to finish before updating yt-dlp.");
        }
        // The preview downloads again later (from the new yt-dlp); never two yt-dlp runs.
        if !st.preview_run.stop_and_wait(preview::STOP_WAIT) {
            return refuse("The preview download did not stop; try the update again.");
        }
        let tools = match st.tools.get_or_locate(&guard, || locate_sidecars(&app)) {
            Ok(t) => t,
            Err(e) => return refuse(&e),
        };
        if !tools.ytdlp_updatable {
            return refuse(state::NOT_UPDATABLE);
        }
        // The button only shows when a check found a newer release: agree with it.
        let current = current_ytdlp_version(&app, &tools);
        if let Some(c) = st
            .update_check
            .says_up_to_date(current.as_deref(), std::time::Instant::now())
        {
            let have = c.current.unwrap_or_default();
            return refuse(&format!(
                "yt-dlp {have} is already the latest version; there is nothing to update."
            ));
        }
        let mut sink = |l: ActivityLine| activity(&app, None, l);
        let data_dir = match app.path().app_data_dir() {
            Ok(d) => d,
            Err(e) => return refuse(&format!("cannot find the app data folder: {e}")),
        };
        match cc_download::update_ytdlp(&tools.ytdlp, &data_dir, &mut sink) {
            Ok(v) => {
                // Video info saved by the old yt-dlp is not reused by the new one.
                st.info_cache.clear();
                // The new version folder is active now; later runs use its launcher. The
                // old folder is removed at the next start, after the new one has run.
                if let Some(p) = app
                    .path()
                    .app_data_dir()
                    .ok()
                    .and_then(|d| cc_download::active_launcher(&d))
                {
                    st.tools.set_ytdlp_path(p);
                }
                st.tools.set_ytdlp_version(Some(v.clone()));
                st.update_check
                    .after_update(Some(v.clone()), tools.ytdlp_updatable);
                Ok(v)
            }
            Err(e) => {
                // Nothing was switched (the old folder stays active); locate again anyway.
                st.tools.invalidate();
                // Every step is already in the log (update_ytdlp logs them).
                let msg = e.to_string();
                log_failure(&app, &msg, None);
                Err(msg)
            }
        }
    })
    .await?
}

/// "Use the bundled yt-dlp": go back from an updated copy to the build in the app.
#[tauri::command]
async fn use_bundled_ytdlp(app: AppHandle) -> Result<String, String> {
    blocking(move || {
        let st = app.state::<AppState>();
        let refuse = |msg: &str| {
            log_failure(&app, msg, None);
            Err(msg.to_string())
        };
        let Ok(guard) = st.updating.try_lock() else {
            return refuse("An update is running; try again when it has finished.");
        };
        if st.slot.is_busy() {
            return refuse("Wait for the current job to finish.");
        }
        // As for an update: never two yt-dlp runs, and none from a folder about to go.
        if !st.preview_run.stop_and_wait(preview::STOP_WAIT) {
            return refuse("The preview download did not stop; try again.");
        }
        let data_dir = match app.path().app_data_dir() {
            Ok(d) => d,
            Err(e) => return refuse(&format!("cannot find the app data folder: {e}")),
        };
        let exe_dir = paths::exe_dir()?;
        let bundle = pipeline::bundled_ytdlp_dir(&exe_dir, &resource_dir(&app, &exe_dir));
        app_line(&app, Level::Info, "Going back to the bundled yt-dlp");
        if let Err(e) =
            cc_download::use_bundled_ytdlp(&bundle, &data_dir, cc_download::RunFrom::PLATFORM)
        {
            let msg = format!("Could not go back to the bundled yt-dlp: {e}");
            st.tools.invalidate();
            return refuse(&msg);
        }
        // Locate again: the version, the updatable flag and the path all change.
        st.tools.invalidate();
        st.info_cache.clear();
        let tools = st.tools.get_or_locate(&guard, || locate_sidecars(&app))?;
        let v = current_ytdlp_version(&app, &tools).unwrap_or_default();
        st.update_check
            .after_update(Some(v.clone()), tools.ytdlp_updatable);
        app_line(&app, Level::Info, format!("yt-dlp is now the bundled {v}"));
        Ok(v)
    })
    .await?
}

fn log_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_log_dir()
        .map_err(|e| format!("cannot find the log folder: {e}"))
}

#[tauri::command]
async fn read_log(app: AppHandle) -> Result<String, String> {
    blocking(move || {
        let st = app.state::<AppState>();
        let log = st.log.get().ok_or("The log file is not open.")?;
        Ok(log.read_tail(READ_TAIL_BYTES))
    })
    .await?
}

#[tauri::command]
fn open_log_folder(app: AppHandle) -> Result<(), String> {
    let dir = log_dir(&app)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create the log folder: {e}"))?;
    tauri_plugin_opener::open_path(&dir, None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
async fn diagnostics(app: AppHandle) -> Result<String, String> {
    blocking(move || {
        let st = app.state::<AppState>();
        app_line(&app, Level::Info, "Making a diagnostics report");
        // No lock: a tool that hangs here must not make Start and Update say an update is
        // running. Running the active copy is safe without it: a version folder is never
        // changed once the record names it, and a folder a yt-dlp of this process runs from
        // is never deleted (cc_download's in-use registry).
        let exe_dir = paths::exe_dir()?;
        let places = diag::Places {
            resource_dir: resource_dir(&app, &exe_dir),
            exe_dir,
            data_dir: app.path().app_data_dir().ok(),
            log_dir: log_dir(&app).ok(),
            update_check: st.update_check.last(),
            running_ytdlp: st.tools.cached().map(|t| (t.ytdlp, t.ytdlp_problem)),
        };
        let lines = st
            .log
            .get()
            .map(|l| l.last_lines(diag::REPORT_LOG_LINES))
            .unwrap_or_default();
        let version = app.package_info().version.to_string();
        Ok(diag::report(&places, &version, &lines))
    })
    .await?
}

/// Paths in the log and the diagnostics report: the home folder shows as `~`, and paths
/// outside it are hidden unless they are in one of the app's own folders.
fn set_log_folders(app: &AppHandle) {
    let p = app.path();
    let temp = std::env::temp_dir();
    let mut folders: Vec<PathBuf> = [
        paths::exe_dir().ok(),
        p.resource_dir().ok(),
        p.app_data_dir().ok(),
        p.app_log_dir().ok(),
        std::fs::canonicalize(&temp).ok(),
        Some(temp),
    ]
    .into_iter()
    .flatten()
    .collect();
    // macOS: the app may show as /Applications/ClipCutter.app/Contents/MacOS; keep the
    // whole bundle (Resources, Frameworks).
    if let Some(b) = folders.first().and_then(|d| diag::app_bundle(d)) {
        folders.push(b);
    }
    cc_core::activity::set_app_folders(folders);
}

/// The first log line of a run: app version, OS and processor.
fn log_startup(app: &AppHandle) {
    let version = app.package_info().version.to_string();
    let cpu = diag::cpu();
    app_line(
        app,
        Level::Info,
        format!(
            "ClipCutter {version} starting on {}, {} ({})",
            diag::os_description(),
            std::env::consts::ARCH,
            cpu.describe()
        ),
    );
}

/// A close or quit request: if a job runs, hold it, cancel the job (which kills
/// ffmpeg/yt-dlp and removes the part files and work folder), wait for that
/// cleanup (at most [`state::EXIT_WAIT`]) and then quit. Returns whether to hold.
fn hold_exit_for_job(app: &AppHandle) -> bool {
    let st = app.state::<AppState>();
    match st.exit.request(&st.slot) {
        ExitDecision::Proceed => false,
        ExitDecision::Hold => true,
        ExitDecision::StopJobFirst => {
            let handle = app.clone();
            let spawned = std::thread::Builder::new()
                .name("clipcutter-exit".into())
                .spawn(move || {
                    let st = handle.state::<AppState>();
                    st.exit.stop_and_wait(&st.slot, state::EXIT_WAIT);
                    handle.exit(0);
                });
            if spawned.is_err() {
                // Cannot wait off the main thread: at least ask the job to stop.
                st.exit.stop_and_wait(&st.slot, std::time::Duration::ZERO);
                return false;
            }
            true
        }
    }
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .setup(|app| {
            set_log_folders(app.handle());
            if let Ok(dir) = log_dir(app.handle()) {
                let _ = app.state::<AppState>().log.set(Arc::new(LogFile::new(dir)));
            }
            // Log the startup line, then locate the sidecars and prepare the updatable yt-dlp
            // copy once, off the main thread.
            let handle = app.handle().clone();
            std::thread::Builder::new()
                .name("clipcutter-sidecars".into())
                .spawn(move || {
                    log_startup(&handle);
                    let _ = sidecars(&handle);
                })?;
            let handle = app.handle().clone();
            std::thread::Builder::new()
                .name("clipcutter-sweep".into())
                .spawn(move || sweep_stale_files(&handle))?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            video_info,
            check_ranges,
            start_job,
            cancel_job,
            default_output_dir,
            pick_output_dir,
            reveal_output,
            tool_versions,
            check_ytdlp_update,
            update_ytdlp,
            use_bundled_ytdlp,
            preview_video,
            discard_preview,
            read_log,
            open_log_folder,
            diagnostics
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if hold_exit_for_job(window.app_handle()) {
                    api.prevent_close();
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building ClipCutter")
        .run(|app, event| match event {
            tauri::RunEvent::ExitRequested { api, .. } => {
                if hold_exit_for_job(app) {
                    api.prevent_exit();
                }
            }
            // The process exits without dropping the state: remove the saved look-ups now.
            tauri::RunEvent::Exit => {
                let st = app.state::<AppState>();
                st.info_cache.clear();
                st.preview_run.cancel();
                st.preview.clear();
            }
            _ => {}
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_with_unknown_length_are_checked_for_syntax_only() {
        // yt-dlp reported no duration: the UI sends 0.
        let r = ranges_for("1:00 - end\n0:10 - 0:20", 0.0);
        assert!(r.ok, "{:?}", r.error);
        assert_eq!(r.ranges.len(), 2);
        assert!(!ranges_for("1:00 - 0:30", 0.0).ok);
        assert!(!ranges_for("nonsense", f64::NAN).ok);
        // A known length still bounds the ranges.
        let r = ranges_for("1:00 - 5:00", 120.0);
        assert!(!r.ok);
        assert!(ranges_for("1:00 - end", 120.0).ok);
        assert!(!ranges_for(&"1".repeat(job::MAX_RANGES_TEXT_LEN + 1), 0.0).ok);
    }

    /// With an app manifest (build.rs), Tauri rejects every command that has no permission:
    /// each command in `generate_handler!` must be in build.rs's COMMANDS and allowed in
    /// capabilities/default.json, or the UI's call fails ("not allowed by ACL").
    #[test]
    fn every_command_is_declared_and_allowed() {
        let lib = include_str!("lib.rs");
        let start = lib.find("generate_handler![").expect("handler list") + 18;
        let end = start + lib[start..].find(']').unwrap();
        let handlers: Vec<&str> = lib[start..end]
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        assert!(handlers.len() > 10, "{handlers:?}");
        let build = include_str!("../build.rs");
        let caps = include_str!("../capabilities/default.json");
        for h in handlers {
            assert!(
                build.contains(&format!("\"{h}\"")),
                "{h} missing in build.rs"
            );
            let perm = format!("\"allow-{}\"", h.replace('_', "-"));
            assert!(caps.contains(&perm), "{perm} missing in capabilities");
        }
    }

    #[test]
    fn a_timed_out_ytdlp_is_not_responding() {
        use cc_download::DlError;
        let t = DlError::Timeout("yt-dlp took longer than 30 s printing its version".into());
        assert_eq!(ytdlp_problem(&t), Some("notResponding"));
        assert_eq!(
            ytdlp_problem(&t.with_output("still loading")),
            Some("notResponding")
        );
        assert_eq!(
            ytdlp_problem(&DlError::Io("could not start yt-dlp: No such file".into())),
            None
        );
        assert_eq!(
            ytdlp_problem(&DlError::Ytdlp("exit code 1".into())),
            Some("notWorking")
        );
    }
}
