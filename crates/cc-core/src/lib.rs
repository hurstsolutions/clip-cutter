//! Time ranges, edit plans and ffmpeg/ffprobe for ClipCutter. See docs/DESIGN.md.
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, thiserror::Error, Clone, PartialEq)]
pub enum CoreError {
    #[error("{0}")]
    BadTimecode(String),
    #[error("{0}")]
    BadRange(String),
    #[error("{0}")]
    BadPlan(String),
    #[error("ffprobe failed: {0}")]
    Probe(String),
    #[error("ffmpeg failed: {0}")]
    Ffmpeg(String),
    #[error("cancelled")]
    Cancelled,
}

/// End may be `None` in parsed input meaning "end of media"; resolved ranges always have an end.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct TimeRange {
    pub start: Duration,
    pub end: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputMode {
    Separate,
    Joined,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transitions {
    pub fade_in: bool,
    pub fade_out: bool,
    /// Cross dissolve between neighbouring ranges (Joined mode only).
    pub between: bool,
    pub duration: Duration,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EditPlan {
    pub ranges: Vec<TimeRange>,
    pub mode: OutputMode,
    pub transitions: Transitions,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MediaInfo {
    pub duration: Duration,
    pub has_audio: bool,
    pub width: u32,
    pub height: u32,
    /// Frames per second as a rational, e.g. (30000, 1001).
    pub fps: (u32, u32),
}

#[derive(Debug, Clone, PartialEq)]
pub struct FfmpegJob {
    /// Arguments after the ffmpeg program name.
    pub args: Vec<std::ffi::OsString>,
    pub output: PathBuf,
    /// Length of the output, used for progress.
    pub expected_duration: Duration,
}

/// Parse one timecode (see DESIGN.md "Time ranges").
pub fn parse_timecode(_s: &str) -> Result<Duration, CoreError> {
    todo!()
}

/// Parse the ranges text box. `duration` resolves `end` and is used for bounds checks when given.
pub fn parse_ranges(_text: &str, _duration: Option<Duration>) -> Result<Vec<TimeRange>, CoreError> {
    todo!()
}

pub fn validate_plan(_plan: &EditPlan, _info: &MediaInfo) -> Result<(), CoreError> {
    todo!()
}

/// Make a title safe as a file name on macOS and Windows.
pub fn sanitize_file_stem(_title: &str, _fallback: &str) -> String {
    todo!()
}

/// Return `dir/stem.ext`, or `dir/stem (2).ext` etc. if taken.
pub fn unique_output_path(_dir: &Path, _stem: &str, _ext: &str) -> PathBuf {
    todo!()
}

/// Build the ffmpeg jobs for a plan. Output paths are made unique at build time.
pub fn build_jobs(
    _input: &Path,
    _out_dir: &Path,
    _stem: &str,
    _plan: &EditPlan,
    _info: &MediaInfo,
) -> Result<Vec<FfmpegJob>, CoreError> {
    todo!()
}

pub fn probe(_ffprobe: &Path, _input: &Path) -> Result<MediaInfo, CoreError> {
    todo!()
}

/// Run one job. `on_progress` gets 0.0..=1.0. Kills ffmpeg and removes the partial output on cancel.
pub fn run_ffmpeg(
    _ffmpeg: &Path,
    _job: &FfmpegJob,
    _cancel: &Arc<AtomicBool>,
    _on_progress: &mut dyn FnMut(f32),
) -> Result<(), CoreError> {
    todo!()
}
