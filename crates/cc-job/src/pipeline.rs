//! The real job pipeline: cc-download and cc-core with the bundled sidecars.
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use cc_core::activity::ActivityLine;
use cc_core::sections::Section;
use cc_core::{EditPlan, FfmpegJob, MediaInfo, TimeRange};
use cc_download::{DlProgress, InfoCache, VideoInfo, VideoUrl};

use crate::job::{JobError, Pipeline};
use crate::paths::sidecar_path;

#[derive(Debug, Clone)]
pub struct Sidecars {
    /// The launcher of the active version folder in the app data folder
    /// (`<app data>/yt-dlp/<version>/`), or the bundled one if that failed.
    pub ytdlp: PathBuf,
    pub ytdlp_updatable: bool,
    /// Why the bundled yt-dlp is used instead of a version folder, if it is.
    pub ytdlp_problem: Option<String>,
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    /// JavaScript runtime yt-dlp needs for YouTube. Optional: if it is missing,
    /// yt-dlp is run without it.
    pub deno: Option<PathBuf>,
}

impl Sidecars {
    /// `exe_dir`: where ffmpeg, ffprobe and deno are (Tauri externalBin). `resource_dir`:
    /// the app's resources, which hold the bundled yt-dlp folder (`yt-dlp-onedir/`); in
    /// dev builds and on Linux it may also sit next to the executable.
    pub fn locate(exe_dir: &Path, resource_dir: &Path, data_dir: &Path) -> Result<Self, String> {
        let bundle = bundled_ytdlp_dir(exe_dir, resource_dir);
        let bundled = cc_download::launcher_in(&bundle);
        let ffmpeg = sidecar_path(exe_dir, "ffmpeg");
        let ffprobe = sidecar_path(exe_dir, "ffprobe");
        let deno = Some(sidecar_path(exe_dir, "deno")).filter(|p| p.is_file());
        for p in [&bundled, &ffmpeg, &ffprobe] {
            if !p.is_file() {
                return Err(format!(
                    "A bundled tool is missing: {}. Please reinstall ClipCutter.",
                    p.file_name().unwrap_or_default().to_string_lossy()
                ));
            }
        }
        let (ytdlp, ytdlp_updatable, ytdlp_problem) =
            match cc_download::ensure_updatable_copy(&bundle, data_dir) {
                Ok(p) => (p, true, None),
                Err(e) => (bundled, false, Some(e.to_string())),
            };
        Ok(Self {
            ytdlp,
            ytdlp_updatable,
            ytdlp_problem,
            ffmpeg,
            ffprobe,
            deno,
        })
    }
}

/// The bundled yt-dlp folder: `<resources>/yt-dlp-onedir`, else next to the executable.
pub fn bundled_ytdlp_dir(exe_dir: &Path, resource_dir: &Path) -> PathBuf {
    let in_resources = cc_download::bundled_dir(resource_dir);
    if cc_download::launcher_in(&in_resources).is_file() {
        return in_resources;
    }
    let next_to_exe = cc_download::bundled_dir(exe_dir);
    if cc_download::launcher_in(&next_to_exe).is_file() {
        return next_to_exe;
    }
    in_resources
}

/// `ffmpeg -version`, first line parsed.
pub fn ffmpeg_version(ffmpeg: &Path) -> Option<String> {
    let mut cmd = std::process::Command::new(ffmpeg);
    cmd.arg("-version").stdin(std::process::Stdio::null());
    cc_core::child::die_with_parent(&mut cmd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().ok()?;
    crate::paths::parse_ffmpeg_version(&String::from_utf8_lossy(&out.stdout))
}

pub struct ToolPipeline {
    pub tools: Sidecars,
    /// The info look-ups of this process (the app's `video_info` and the job's own), so one
    /// job asks YouTube about its video once. `None`: every step asks yt-dlp again.
    pub info_cache: Option<Arc<InfoCache>>,
}

impl ToolPipeline {
    /// Run the look-up and keep yt-dlp's JSON in `cache` for the download.
    pub fn fetch_and_keep(
        tools: &Sidecars,
        cache: Option<&InfoCache>,
        url: &VideoUrl,
        cancel: &Arc<AtomicBool>,
        activity: &mut dyn FnMut(ActivityLine),
    ) -> Result<VideoInfo, cc_download::DlError> {
        let got = cc_download::fetch_info(
            &tools.ytdlp,
            Some(&tools.ffmpeg),
            tools.deno.as_deref(),
            url,
            cancel,
            &mut *activity,
        )?;
        if let Some(c) = cache {
            if let Err(e) = c.put(url, &got.json) {
                activity(ActivityLine::new(
                    cc_core::activity::Level::Warn,
                    cc_core::activity::Source::App,
                    format!("Could not keep the video info for the download: {e}"),
                ));
            }
        }
        Ok(got.info)
    }
}

impl Pipeline for ToolPipeline {
    fn validate_url(&self, url: &str) -> Result<VideoUrl, JobError> {
        Ok(cc_download::validate_url(url)?)
    }

    fn cached_info(&self, url: &VideoUrl) -> Option<(VideoInfo, Duration)> {
        let c = self.info_cache.as_ref()?.get_for_job(url)?;
        Some((c.info, c.age))
    }

    fn fetch_info(
        &self,
        url: &VideoUrl,
        cancel: &Arc<AtomicBool>,
        activity: &mut dyn FnMut(ActivityLine),
    ) -> Result<VideoInfo, JobError> {
        Ok(Self::fetch_and_keep(
            &self.tools,
            self.info_cache.as_deref(),
            url,
            cancel,
            activity,
        )?)
    }

    fn download(
        &self,
        url: &VideoUrl,
        work_dir: &Path,
        cancel: &Arc<AtomicBool>,
        on_progress: &mut dyn FnMut(DlProgress),
        activity: &mut dyn FnMut(ActivityLine),
    ) -> Result<PathBuf, JobError> {
        // The look-up from Load (held since the job took it) or from this job's info step:
        // no third look-up.
        let saved = self
            .info_cache
            .as_ref()
            .and_then(|c| c.take_for_job(url).or_else(|| c.get(url).map(|i| i.json)));
        let result = cc_download::download(
            &self.tools.ytdlp,
            &self.tools.ffmpeg,
            self.tools.deno.as_deref(),
            url,
            saved.as_deref(),
            work_dir,
            cancel,
            on_progress,
            activity,
        );
        // The saved info has done its job: the next job for this video looks it up afresh.
        // If its links had gone stale (the download fell back to the URL), this also keeps
        // the next job from trying them again.
        if saved.is_some() {
            if let Some(c) = &self.info_cache {
                c.remove(url);
            }
        }
        Ok(result?)
    }

    fn download_sections(
        &self,
        url: &VideoUrl,
        sections: &[Section],
        work_dir: &Path,
        cancel: &Arc<AtomicBool>,
        on_progress: &mut dyn FnMut(DlProgress),
        activity: &mut dyn FnMut(ActivityLine),
    ) -> Result<Vec<PathBuf>, JobError> {
        // The look-up the job took (even past the 30-minute mark), as for the whole video;
        // left held, so a whole-video download after failed parts still has it.
        let saved = self
            .info_cache
            .as_ref()
            .and_then(|c| c.held_for_job(url).or_else(|| c.get(url).map(|i| i.json)));
        let result = cc_download::download_sections(
            &self.tools.ytdlp,
            &self.tools.ffmpeg,
            self.tools.deno.as_deref(),
            url,
            saved.as_deref(),
            sections,
            work_dir,
            cancel,
            on_progress,
            activity,
        );
        // As for the whole video, the saved info has done its job once the parts are in. If
        // the parts failed, the whole-video download that follows may still use it.
        if saved.is_some() && result.is_ok() {
            if let Some(c) = &self.info_cache {
                let _ = c.take_for_job(url);
                c.remove(url);
            }
        }
        Ok(result?)
    }

    fn check_plan_early(
        &self,
        req: &crate::job::CheckedRequest,
        length: Duration,
    ) -> Result<(), JobError> {
        crate::job::early_plan_check(req, length)
    }

    fn probe(
        &self,
        input: &Path,
        activity: &mut dyn FnMut(ActivityLine),
    ) -> Result<MediaInfo, JobError> {
        Ok(cc_core::probe(&self.tools.ffprobe, input, activity)?)
    }

    fn parse_ranges(&self, text: &str, duration: Duration) -> Result<Vec<TimeRange>, JobError> {
        Ok(cc_core::parse_ranges(text, Some(duration))?)
    }

    fn validate_plan(&self, plan: &EditPlan, info: &MediaInfo) -> Result<(), JobError> {
        Ok(cc_core::validate_plan(plan, info)?)
    }

    fn file_stem(&self, title: &str, id: &str) -> String {
        cc_core::sanitize_file_stem(title, id)
    }

    fn build_jobs(
        &self,
        input: &Path,
        out_dir: &Path,
        stem: &str,
        plan: &EditPlan,
        info: &MediaInfo,
        work_dir: &Path,
    ) -> Result<Vec<FfmpegJob>, JobError> {
        Ok(cc_core::build_jobs(
            input, out_dir, stem, plan, info, work_dir,
        )?)
    }

    fn run(
        &self,
        job: &FfmpegJob,
        cancel: &Arc<AtomicBool>,
        on_progress: &mut dyn FnMut(f32, &str),
        activity: &mut dyn FnMut(ActivityLine),
    ) -> Result<PathBuf, JobError> {
        Ok(cc_core::run_ffmpeg(
            &self.tools.ffmpeg,
            job,
            cancel,
            on_progress,
            activity,
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_folder_in_resources_or_next_to_the_exe() {
        let d = tempfile::tempdir().unwrap();
        let (exe, res) = (d.path().join("bin"), d.path().join("res"));
        assert_eq!(bundled_ytdlp_dir(&exe, &res), res.join("yt-dlp-onedir"));
        let l = cc_download::launcher_in(&exe.join("yt-dlp-onedir"));
        std::fs::create_dir_all(l.parent().unwrap()).unwrap();
        std::fs::write(&l, "x").unwrap();
        assert_eq!(bundled_ytdlp_dir(&exe, &res), exe.join("yt-dlp-onedir"));
        let l = cc_download::launcher_in(&res.join("yt-dlp-onedir"));
        std::fs::create_dir_all(l.parent().unwrap()).unwrap();
        std::fs::write(&l, "x").unwrap();
        assert_eq!(bundled_ytdlp_dir(&exe, &res), res.join("yt-dlp-onedir"));
    }
}
