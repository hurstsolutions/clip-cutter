//! ClipCutter Tauri app: commands, the job thread and events to the UI.
use cc_job::pipeline;
pub use cc_job::{job, paths};

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

use job::{JobRequest, JobSlot, RangesCheck, VideoInfoDto};
use paths::OutputRegistry;
use pipeline::{Sidecars, ToolPipeline};

pub const PROGRESS_EVENT: &str = "job-progress";

#[derive(Default)]
struct AppState {
    slot: Arc<JobSlot>,
    outputs: Arc<OutputRegistry>,
    /// Serialises yt-dlp updates with each other.
    updating: std::sync::Mutex<()>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolVersions {
    yt_dlp: Option<String>,
    ffmpeg: Option<String>,
}

fn sidecars(app: &AppHandle) -> Result<Sidecars, String> {
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("cannot find the app data folder: {e}"))?;
    Sidecars::locate(&paths::exe_dir()?, &data_dir)
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn video_info(app: AppHandle, url: String) -> Result<VideoInfoDto, String> {
    let url = cc_download::validate_url(&url).map_err(|e| e.to_string())?;
    let tools = sidecars(&app)?;
    blocking(move || {
        let never = Arc::new(AtomicBool::new(false));
        cc_download::fetch_info(&tools.ytdlp, tools.deno.as_deref(), &url, &never)
            .map(|v| job::video_info_dto(&v))
            .map_err(|e| e.to_string())
    })
    .await?
}

#[tauri::command]
fn check_ranges(text: String, duration_secs: f64) -> RangesCheck {
    if text.len() > job::MAX_RANGES_TEXT_LEN {
        return RangesCheck {
            ok: false,
            ranges: vec![],
            error: Some("The ranges text is too long.".into()),
        };
    }
    job::ranges_check(cc_core::parse_ranges(
        &text,
        job::duration_from_secs(duration_secs),
    ))
}

#[tauri::command]
fn start_job(
    app: AppHandle,
    state: State<'_, AppState>,
    request: JobRequest,
) -> Result<u64, String> {
    let checked = job::check_request(&request)?;
    // Fail fast on things the user can fix before anything is downloaded.
    cc_download::validate_url(&checked.url).map_err(|e| e.to_string())?;
    // Syntax check only: the real length is not known yet, so `end` resolves against a
    // placeholder; the job checks the ranges again against the downloaded video.
    cc_core::parse_ranges(
        &checked.ranges_text,
        Some(std::time::Duration::from_secs(100 * 3600)),
    )
    .map_err(|e| e.to_string())?;
    let tools = sidecars(&app)?;

    let _no_update = state
        .updating
        .try_lock()
        .map_err(|_| "Wait for the yt-dlp update to finish.".to_string())?;
    let (id, cancel) = state.slot.try_start()?;
    let slot = state.slot.clone();
    let outputs = state.outputs.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("clipcutter-job-{id}"))
        .spawn(move || {
            let pipeline = ToolPipeline { tools };
            let emitter = app.clone();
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
            let last = job::run_job(&pipeline, &checked, &mut env);
            // Free the slot first so the UI can start the next job as soon as it sees this event.
            slot.finish(id);
            let _ = app.emit(PROGRESS_EVENT, last);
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

#[tauri::command]
fn default_output_dir(app: AppHandle) -> Result<String, String> {
    let p = app.path();
    paths::default_output_dir(p.video_dir().ok(), p.home_dir().ok())
        .map(|d| d.to_string_lossy().into_owned())
        .ok_or_else(|| "Cannot find your Videos folder.".to_string())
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
        Some(fp) => fp
            .into_path()
            .map(|p| Some(p.to_string_lossy().into_owned()))
            .map_err(|e| e.to_string()),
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
    let tools = sidecars(&app)?;
    blocking(move || ToolVersions {
        yt_dlp: cc_download::ytdlp_version(&tools.ytdlp).ok(),
        ffmpeg: pipeline::ffmpeg_version(&tools.ffmpeg),
    })
    .await
}

#[tauri::command]
async fn update_ytdlp(app: AppHandle) -> Result<String, String> {
    let tools = sidecars(&app)?;
    if !tools.ytdlp_updatable {
        return Err("yt-dlp cannot be updated: the app data folder is not writable.".into());
    }
    let app2 = app.clone();
    blocking(move || {
        let st = app2.state::<AppState>();
        // start_job holds this lock while it reserves the job slot, so the two cannot race.
        let _guard = st
            .updating
            .try_lock()
            .map_err(|_| "An update is already running.".to_string())?;
        if st.slot.is_busy() {
            return Err("Wait for the current job to finish before updating yt-dlp.".to_string());
        }
        cc_download::update_ytdlp(&tools.ytdlp).map_err(|e| e.to_string())
    })
    .await?
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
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
        .run(tauri::generate_context!())
        .expect("error while running ClipCutter");
}
