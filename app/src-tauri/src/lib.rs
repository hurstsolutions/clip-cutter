//! ClipCutter Tauri app: commands, the job thread and events to the UI.
use cc_job::pipeline;
pub use cc_job::{job, paths};

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

use job::{JobRequest, JobSlot, RangesCheck, VideoInfoDto};
use paths::OutputRegistry;
use pipeline::{Sidecars, ToolPipeline};
use state::{ExitControl, ExitDecision, OutputDirs, ToolCache};

mod state;
mod sweep_shim;

pub const PROGRESS_EVENT: &str = "job-progress";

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
    exit: ExitControl,
    /// Held while yt-dlp is updated, while the sidecars are located (which can
    /// rewrite the updatable yt-dlp copy) and while start_job reserves the slot.
    updating: Mutex<()>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolVersions {
    yt_dlp: Option<String>,
    ffmpeg: Option<String>,
}

fn locate_sidecars(app: &AppHandle) -> Result<Sidecars, String> {
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("cannot find the app data folder: {e}"))?;
    Sidecars::locate(&paths::exe_dir()?, &data_dir)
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
        let tools = sidecars(&app)?;
        let never = Arc::new(AtomicBool::new(false));
        cc_download::fetch_info(&tools.ytdlp, tools.deno.as_deref(), &url, &never)
            .map(|v| job::video_info_dto(&v))
            .map_err(|e| e.to_string())
    })
    .await?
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
    // check_request trims the folder; use the exact allowlisted path instead,
    // so a picked folder whose name ends in a space is the one written to.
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
    let slot = state.slot.clone();
    let outputs = state.outputs.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("clipcutter-job-{id}"))
        .spawn(move || {
            let emitter = app.clone();
            state::run_guarded(
                &slot,
                id,
                || {
                    let pipeline = ToolPipeline { tools };
                    let mut emit = |e: job::ProgressEvent| {
                        let _ = emitter.emit(PROGRESS_EVENT, e);
                    };
                    let mut on_output = |p: &std::path::Path| outputs.add(p);
                    let mut env = job::JobEnv {
                        id,
                        cancel,
                        temp_parent: std::env::temp_dir(),
                        emit: &mut emit,
                        on_output: &mut on_output,
                    };
                    job::run_job(&pipeline, &checked, &mut env)
                },
                |last| {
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

/// Remove what a crashed or killed run left behind. Runs on its own thread at startup.
fn sweep_stale_files(app: &AppHandle) {
    let output_dirs: Vec<PathBuf> = default_dir(app).into_iter().collect();
    // SWEEP: replace `sweep_shim::sweep_stale` with `cc_job::sweep_stale` and
    // delete src/sweep_shim.rs once cc-job has it.
    sweep_shim::sweep_stale(&std::env::temp_dir(), &output_dirs, SWEEP_OLDER_THAN);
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
        Ok(ToolVersions {
            yt_dlp: st
                .tools
                .ytdlp_version(|| cc_download::ytdlp_version(&tools.ytdlp).ok()),
            ffmpeg: st
                .tools
                .ffmpeg_version(|| pipeline::ffmpeg_version(&tools.ffmpeg)),
        })
    })
    .await?
}

#[tauri::command]
async fn update_ytdlp(app: AppHandle) -> Result<String, String> {
    blocking(move || {
        let st = app.state::<AppState>();
        // start_job holds this lock while it reserves the job slot, so the two cannot race;
        // locating the sidecars (which may rewrite the yt-dlp copy) holds it too.
        let guard = st
            .updating
            .try_lock()
            .map_err(|_| "An update is already running.".to_string())?;
        if st.slot.is_busy() {
            return Err("Wait for the current job to finish before updating yt-dlp.".to_string());
        }
        let tools = st.tools.get_or_locate(&guard, || locate_sidecars(&app))?;
        if !tools.ytdlp_updatable {
            return Err("yt-dlp cannot be updated: the app data folder is not writable.".into());
        }
        match cc_download::update_ytdlp(&tools.ytdlp) {
            Ok(v) => {
                st.tools.set_ytdlp_version(Some(v.clone()));
                Ok(v)
            }
            Err(e) => {
                // The copy may be broken now: locate (and re-copy) again next time.
                st.tools.invalidate();
                Err(e.to_string())
            }
        }
    })
    .await?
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
            // Locate the sidecars and prepare the updatable yt-dlp copy once, off the main thread.
            let handle = app.handle().clone();
            std::thread::Builder::new()
                .name("clipcutter-sidecars".into())
                .spawn(move || {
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
            update_ytdlp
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
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { api, .. } = event {
                if hold_exit_for_job(app) {
                    api.prevent_exit();
                }
            }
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
}
