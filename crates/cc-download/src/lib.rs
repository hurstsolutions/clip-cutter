//! YouTube URL validation and yt-dlp for ClipCutter. See docs/DESIGN.md.
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, thiserror::Error, Clone, PartialEq)]
pub enum DlError {
    #[error("{0}")]
    BadUrl(String),
    #[error("yt-dlp failed: {0}")]
    Ytdlp(String),
    #[error("video unavailable: {0}")]
    Unavailable(String),
    #[error("cancelled")]
    Cancelled,
    #[error("io: {0}")]
    Io(String),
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DlProgress {
    /// 0.0..=1.0 across all streams yt-dlp downloads (video + audio), best effort.
    pub fraction: f32,
}

pub fn validate_url(_s: &str) -> Result<VideoUrl, DlError> {
    todo!()
}

pub fn fetch_info(_ytdlp: &Path, _url: &VideoUrl, _cancel: &Arc<AtomicBool>) -> Result<VideoInfo, DlError> {
    todo!()
}

/// Download into `work_dir` (must exist, private). Returns the merged mp4 path.
pub fn download(
    _ytdlp: &Path,
    _ffmpeg: &Path,
    _url: &VideoUrl,
    _work_dir: &Path,
    _cancel: &Arc<AtomicBool>,
    _on_progress: &mut dyn FnMut(DlProgress),
) -> Result<PathBuf, DlError> {
    todo!()
}

/// `yt-dlp --version`
pub fn ytdlp_version(_ytdlp: &Path) -> Result<String, DlError> {
    todo!()
}

/// Ensure `<data_dir>/bin/yt-dlp[.exe]` exists (copied from `bundled` if missing) and return it.
pub fn ensure_updatable_copy(_bundled: &Path, _data_dir: &Path) -> Result<PathBuf, DlError> {
    todo!()
}

/// Run `yt-dlp -U` on the updatable copy; returns the new version.
pub fn update_ytdlp(_ytdlp_copy: &Path) -> Result<String, DlError> {
    todo!()
}
