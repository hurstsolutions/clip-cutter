//! Time ranges, edit plans and ffmpeg/ffprobe for ClipCutter. See docs/DESIGN.md.
use std::path::PathBuf;
use std::time::Duration;

mod names;
mod plan;
mod process;
mod ranges;
mod timecode;

pub use names::{sanitize_file_stem, unique_output_path};
pub use plan::{build_jobs, validate_plan};
pub use process::{probe, run_ffmpeg};
pub use ranges::parse_ranges;
pub use timecode::parse_timecode;

/// At most this many ranges (DESIGN.md "Rules").
pub(crate) const MAX_RANGES: usize = 50;
/// Each range at least this long.
pub(crate) const MIN_RANGE: Duration = Duration::from_millis(100);
/// Fade/dissolve duration bounds.
pub(crate) const MIN_DISSOLVE: Duration = Duration::from_millis(100);
pub(crate) const MAX_DISSOLVE: Duration = Duration::from_secs(5);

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
