const COMMANDS: &[&str] = &[
    "video_info",
    "check_ranges",
    "start_job",
    "cancel_job",
    "default_output_dir",
    "pick_output_dir",
    "reveal_output",
    "tool_versions",
    "check_ytdlp_update",
    "update_ytdlp",
    "use_bundled_ytdlp",
    "preview_video",
    "discard_preview",
    "read_log",
    "open_log_folder",
    "diagnostics",
];

fn main() {
    // Declaring the app's commands makes each one need an explicit permission
    // in capabilities/, instead of being callable from any webview by default.
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )
    .expect("failed to run tauri-build");
}
