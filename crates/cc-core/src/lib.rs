//! Time ranges, edit plans and ffmpeg/ffprobe for ClipCutter. See docs/DESIGN.md.
use std::path::PathBuf;
use std::time::Duration;

pub mod activity;
pub mod child;
mod names;
mod plan;
mod process;
mod ranges;
pub mod sections;
mod timecode;

pub use names::{sanitize_file_stem, unique_output_path};
pub use plan::{
    build_jobs, build_jobs_from_sources, estimate_disk_use, validate_plan, ClipSource, DiskUse,
};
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
/// A range may end up to this much after the probed duration (YouTube rounds the duration it
/// shows); it is clamped to the real end instead of being rejected.
pub const END_TOLERANCE: Duration = Duration::from_millis(500);

#[derive(Debug, thiserror::Error, Clone, PartialEq)]
pub enum CoreError {
    #[error("{0}")]
    BadTimecode(String),
    #[error("{0}")]
    BadRange(String),
    #[error("{0}")]
    BadPlan(String),
    /// ffprobe failed; the text is mostly ffprobe's own error output.
    #[error("ffprobe failed: {0}")]
    Probe(String),
    /// ffmpeg failed; the text is mostly ffmpeg's own error output.
    #[error("ffmpeg failed: {0}")]
    Ffmpeg(String),
    /// A file or folder around a run could not be made or saved; a plain sentence.
    #[error("{0}")]
    Io(String),
    /// A drive ran (or would run) out of space; the message names which folder.
    #[error("{0}")]
    DiskFull(String),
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
    /// Constant output frame rate as a rational, e.g. (30000, 1001); (0, 1) when unknown.
    /// For variable-frame-rate input this is the stream's base rate, capped at 60.
    pub fps: (u32, u32),
    /// Sample (pixel) aspect ratio of the displayed (upright) picture; (1, 1) for square
    /// pixels or when unknown. Anamorphic video keeps it, so the display aspect is kept.
    pub sar: (u32, u32),
    /// Full-range ("PC", `yuvj*`) video: converted to limited range when re-encoding.
    pub full_range: bool,
    /// Time of the file's first frame or sample (ffprobe's format `start_time`), zero for
    /// most files. A part downloaded with yt-dlp's `--download-sections` keeps the video's
    /// own timestamps, so this is where the part starts on the video's timeline; `duration`
    /// is counted from here.
    pub start: Duration,
}

/// One ffmpeg run that writes intermediate files (see [`FfmpegJob::prepare`]).
#[derive(Debug, Clone, PartialEq)]
pub struct FfmpegStep {
    /// Arguments after the ffmpeg program name, including the output files.
    pub args: Vec<std::ffi::OsString>,
    /// Media length this step processes, used to weight progress.
    pub expected_duration: Duration,
    /// Intermediate files no later step needs: [`run_ffmpeg`] deletes them as soon as this
    /// step has succeeded, so less temporary disk space is used at a time.
    pub remove_after: Vec<PathBuf>,
    /// What this step does, in plain words ("Cutting clip 2 of 3", "Making the dissolve
    /// between clips 1 and 2"), for progress messages and the activity log.
    pub label: String,
}

/// Everything needed to produce one output file.
#[derive(Debug, Clone, PartialEq)]
pub struct FfmpegJob {
    /// Joined edits only: runs that write intermediate clips into `work`, in order, before the
    /// final run. Empty for single-pass jobs.
    pub prepare: Vec<FfmpegStep>,
    /// Folder for the intermediate files. [`run_ffmpeg`] creates it (it must not exist yet) and
    /// always removes it again. `None` when `prepare` is empty.
    pub work: Option<PathBuf>,
    /// Small text files (the concat list) that [`run_ffmpeg`] writes into `work` first.
    pub files: Vec<(PathBuf, String)>,
    /// Arguments of the final run after the ffmpeg program name, *without* the output file:
    /// [`run_ffmpeg`] appends `-f mp4 -y <temp file>`, a file in a fresh private hidden folder
    /// it creates in the output folder, and moves that into place when ffmpeg succeeds.
    pub args: Vec<std::ffi::OsString>,
    /// Wanted output path. The file actually written can get a " (n)" suffix if this name is
    /// taken by the time the job finishes; [`run_ffmpeg`] returns the real path.
    pub output: PathBuf,
    /// Length of the output, used for progress.
    pub expected_duration: Duration,
    /// What the final run does, in plain words ("Cutting clip 1 of 3", "Joining the clips").
    pub label: String,
}
