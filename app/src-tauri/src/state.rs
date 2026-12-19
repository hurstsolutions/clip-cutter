//! App state that the Tauri commands share, kept free of Tauri types so it can
//! be unit tested: the output-folder allowlist, the sidecar cache and the
//! panic-proof job runner and stopping a running job when the app quits.
use std::collections::HashSet;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use cc_job::job::{JobSlot, ProgressEvent, Stage};
use cc_job::pipeline::Sidecars;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------- output folders ----------

pub const OUTPUT_DIR_NOT_ALLOWED: &str =
    "Choose the output folder with \u{201c}Change\u{2026}\u{201d}: only the default folder or one picked in ClipCutter can be used.";

/// Output folders that came from `default_output_dir` or `pick_output_dir` in
/// this process. `start_job` accepts only these, so a compromised webview can
/// not make the app write anywhere it likes. Paths are stored and compared
/// exactly as handed out (no trimming): a folder whose name ends in a space is
/// a different folder from the one without it.
#[derive(Default)]
pub struct OutputDirs(Mutex<HashSet<String>>);

impl OutputDirs {
    pub fn allow(&self, dir: &str) {
        lock(&self.0).insert(dir.to_string());
    }

    pub fn check(&self, dir: &str) -> Result<(), String> {
        if !dir.is_empty() && lock(&self.0).contains(dir) {
            Ok(())
        } else {
            Err(OUTPUT_DIR_NOT_ALLOWED.to_string())
        }
    }
}

// ---------- sidecars ----------

/// The sidecar paths, resolved once (this also prepares the updatable yt-dlp
/// copy), and the tool versions read so far.
#[derive(Default)]
pub struct ToolCache {
    tools: Mutex<Option<Sidecars>>,
    ytdlp_version: Mutex<Option<String>>,
    ffmpeg_version: Mutex<Option<String>>,
}

impl ToolCache {
    pub fn cached(&self) -> Option<Sidecars> {
        lock(&self.tools).clone()
    }

    /// The cached sidecars, or `locate()` them now. The caller must hold the
    /// yt-dlp update lock (passed as `_update`): locating can (re)write the
    /// updatable yt-dlp copy, which must never overlap with `yt-dlp -U`.
    /// Failures are not cached, so a later call tries again.
    pub fn get_or_locate<T>(
        &self,
        _update: &MutexGuard<'_, T>,
        locate: impl FnOnce() -> Result<Sidecars, String>,
    ) -> Result<Sidecars, String> {
        if let Some(t) = self.cached() {
            return Ok(t);
        }
        let t = locate()?;
        *lock(&self.tools) = Some(t.clone());
        Ok(t)
    }

    /// Forget everything, e.g. after a failed update that may have broken the copy.
    pub fn invalidate(&self) {
        *lock(&self.tools) = None;
        *lock(&self.ytdlp_version) = None;
    }

    pub fn ytdlp_version(&self, read: impl FnOnce() -> Option<String>) -> Option<String> {
        cached_or(&self.ytdlp_version, read)
    }

    pub fn ffmpeg_version(&self, read: impl FnOnce() -> Option<String>) -> Option<String> {
        cached_or(&self.ffmpeg_version, read)
    }

    pub fn set_ytdlp_version(&self, v: Option<String>) {
        *lock(&self.ytdlp_version) = v;
    }
}

fn cached_or(m: &Mutex<Option<String>>, read: impl FnOnce() -> Option<String>) -> Option<String> {
    if let Some(v) = lock(m).clone() {
        return Some(v);
    }
    let v = read();
    if v.is_some() {
        lock(m).clone_from(&v);
    }
    v
}

// ---------- the job thread ----------

/// Releases the job slot when dropped, also while unwinding.
struct SlotGuard<'a> {
    slot: &'a JobSlot,
    id: u64,
}

impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        self.slot.finish(self.id);
    }
}

/// Run job `id` (which holds `slot`), then free the slot and `emit` the final
/// event. A panic inside `job` still frees the slot and is reported as an
/// `error` event, so the UI never waits forever and the next job can start.
pub fn run_guarded(
    slot: &JobSlot,
    id: u64,
    job: impl FnOnce() -> ProgressEvent,
    emit: impl FnOnce(ProgressEvent),
) {
    let guard = SlotGuard { slot, id };
    let last = catch_unwind(AssertUnwindSafe(job)).unwrap_or_else(|p| {
        let what = p
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| p.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic".into());
        internal_error(id, &what)
    });
    // Free the slot first so the UI can start the next job as soon as it sees the event.
    drop(guard);
    emit(last);
}

fn internal_error(id: u64, what: &str) -> ProgressEvent {
    let what: String = what.chars().take(300).collect();
    ProgressEvent {
        job_id: id,
        stage: Stage::Error,
        percent: 0.0,
        clip: None,
        clip_count: None,
        message: format!("ClipCutter hit an internal error ({what}). Please try again."),
        outputs: vec![],
        details: None,
        downloaded_bytes: None,
        total_bytes: None,
        speed_bps: None,
        eta_secs: None,
    }
}

// ---------- quitting while a job runs ----------

/// How long quitting waits for a cancelled job to stop ffmpeg/yt-dlp and
/// remove its part files and work folder.
pub const EXIT_WAIT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitDecision {
    /// Nothing to wait for (or waiting is over): let the app quit.
    Proceed,
    /// A job runs: hold the quit, and stop the job with [`ExitControl::stop_and_wait`]
    /// on another thread, then quit again.
    StopJobFirst,
    /// Already stopping the job: keep holding the quit.
    Hold,
}

/// Quitting while a job runs: the job is cancelled (which kills ffmpeg's
/// process tree and removes the part file and work folder) and the quit waits,
/// bounded, until the job thread has finished that cleanup.
#[derive(Default)]
pub struct ExitControl {
    /// 0 = running normally, 1 = stopping the job, 2 = done, quit freely.
    phase: AtomicU64,
    /// Id of the last job started (0 = none).
    last_job: AtomicU64,
}

impl ExitControl {
    pub fn job_started(&self, id: u64) {
        self.last_job.store(id, Ordering::SeqCst);
    }

    /// What to do with a close/quit request.
    pub fn request(&self, slot: &JobSlot) -> ExitDecision {
        match self.phase.load(Ordering::SeqCst) {
            2 => ExitDecision::Proceed,
            1 => ExitDecision::Hold,
            _ if !slot.is_busy() => ExitDecision::Proceed,
            _ => match self
                .phase
                .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => ExitDecision::StopJobFirst,
                Err(2) => ExitDecision::Proceed,
                Err(_) => ExitDecision::Hold,
            },
        }
    }

    /// Cancel the running job and wait until its thread has released the job
    /// slot (it does so only after its cleanup), at most `timeout`. Afterwards
    /// every quit request proceeds. Returns whether the job stopped in time.
    pub fn stop_and_wait(&self, slot: &JobSlot, timeout: Duration) -> bool {
        let start = Instant::now();
        let stopped = loop {
            // Again on every round: a job that was just starting may only now have its id stored.
            slot.cancel(self.last_job.load(Ordering::SeqCst));
            if !slot.is_busy() {
                break true;
            }
            if start.elapsed() >= timeout {
                break false;
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        self.phase.store(2, Ordering::SeqCst);
        stopped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn fake_tools() -> Sidecars {
        Sidecars {
            ytdlp: PathBuf::from("/x/yt-dlp"),
            ytdlp_updatable: true,
            ffmpeg: PathBuf::from("/x/ffmpeg"),
            ffprobe: PathBuf::from("/x/ffprobe"),
            deno: None,
        }
    }

    #[test]
    fn output_dirs_only_allow_what_the_app_handed_out() {
        let d = OutputDirs::default();
        assert!(d.check("/home/u/Videos/ClipCutter").is_err());
        d.allow("/home/u/Videos/ClipCutter");
        d.allow("/tmp/picked");
        assert!(d.check("/home/u/Videos/ClipCutter").is_ok());
        assert!(d.check("/tmp/picked").is_ok());
        assert!(d.check(" /tmp/picked ").is_err());
        assert!(d.check("/tmp/picked ").is_err());
        assert_eq!(d.check("/etc").unwrap_err(), OUTPUT_DIR_NOT_ALLOWED);
        assert!(d.check("/tmp/picked/../../etc").is_err());
        assert!(d.check("/tmp/picked/sub").is_err());
        assert!(d.check("").is_err());
    }

    #[test]
    fn output_dirs_with_surrounding_spaces_match_exactly() {
        let d = OutputDirs::default();
        d.allow("/tmp/My Clips ");
        assert!(d.check("/tmp/My Clips ").is_ok());
        assert!(d.check("/tmp/My Clips").is_err());
        assert!(d.check("/tmp/My Clips  ").is_err());
        d.allow("");
        assert!(d.check("").is_err());
    }

    #[test]
    fn sidecars_are_located_once_and_failures_are_retried() {
        let cache = ToolCache::default();
        let update = Mutex::new(());
        let calls = AtomicUsize::new(0);
        let g = update.lock().unwrap();
        let err = cache.get_or_locate(&g, || {
            calls.fetch_add(1, Ordering::SeqCst);
            Err("missing".into())
        });
        assert_eq!(err.unwrap_err(), "missing");
        assert!(cache.cached().is_none());
        for _ in 0..3 {
            let t = cache
                .get_or_locate(&g, || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(fake_tools())
                })
                .unwrap();
            assert_eq!(t.ffmpeg, PathBuf::from("/x/ffmpeg"));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        cache.invalidate();
        assert!(cache.cached().is_none());
    }

    #[test]
    fn versions_are_cached_and_refreshed_after_update() {
        let cache = ToolCache::default();
        assert_eq!(cache.ytdlp_version(|| None), None);
        assert_eq!(
            cache.ytdlp_version(|| Some("2026.01.01".into())).as_deref(),
            Some("2026.01.01")
        );
        assert_eq!(
            cache
                .ytdlp_version(|| panic!("must not run again"))
                .as_deref(),
            Some("2026.01.01")
        );
        cache.set_ytdlp_version(Some("2026.12.12".into()));
        assert_eq!(cache.ytdlp_version(|| None).as_deref(), Some("2026.12.12"));
        cache.invalidate();
        assert_eq!(cache.ytdlp_version(|| None), None);
        assert_eq!(
            cache.ffmpeg_version(|| Some("7.1".into())).as_deref(),
            Some("7.1")
        );
    }

    #[test]
    fn panicking_job_frees_the_slot_and_reports_an_error() {
        let slot = JobSlot::default();
        let (id, _cancel) = slot.try_start().unwrap();
        let mut got = None;
        run_guarded(
            &slot,
            id,
            || panic!("boom {}", 42),
            |e| {
                // The slot is already free when the final event goes out.
                assert!(!slot.is_busy());
                got = Some(e);
            },
        );
        let e = got.unwrap();
        assert_eq!(e.stage, Stage::Error);
        assert_eq!(e.job_id, id);
        assert!(e.message.contains("boom 42"), "{}", e.message);
        assert!(!slot.is_busy());
        assert!(slot.try_start().is_ok(), "next job can start");
    }

    #[test]
    fn normal_job_emits_its_own_final_event() {
        let slot = JobSlot::default();
        let (id, _c) = slot.try_start().unwrap();
        let done = ProgressEvent {
            job_id: id,
            stage: Stage::Done,
            percent: 100.0,
            clip: None,
            clip_count: None,
            message: "Done".into(),
            outputs: vec!["/o/a.mp4".into()],
            details: None,
            downloaded_bytes: None,
            total_bytes: None,
            speed_bps: None,
            eta_secs: None,
        };
        let mut got = None;
        run_guarded(&slot, id, || done.clone(), |e| got = Some(e));
        assert_eq!(got, Some(done));
        assert!(!slot.is_busy());
    }

    #[test]
    fn slot_is_freed_even_if_emitting_panics() {
        let slot = JobSlot::default();
        let (id, _c) = slot.try_start().unwrap();
        let r = catch_unwind(AssertUnwindSafe(|| {
            run_guarded(&slot, id, || panic!("job"), |_| panic!("emit"))
        }));
        assert!(r.is_err());
        assert!(!slot.is_busy());
    }

    // ----- quitting while a job runs, with a fake pipeline -----

    mod exit {
        use super::super::*;
        use cc_core::activity::ActivityLine;
        use cc_core::{EditPlan, FfmpegJob, MediaInfo, TimeRange};
        use cc_download::{VideoInfo, VideoUrl};
        use cc_job::job::{run_job, CheckedRequest, JobEnv, JobError, Pipeline};
        use std::path::{Path, PathBuf};
        use std::sync::atomic::AtomicBool;
        use std::sync::{mpsc, Arc};

        /// Downloads "forever" (until cancelled), leaving a part file in the
        /// work folder like yt-dlp; `cleanup` is how long stopping takes.
        struct SlowDownload {
            cleanup: Duration,
            ignore_cancel: bool,
            work: mpsc::Sender<PathBuf>,
        }

        impl Pipeline for SlowDownload {
            fn validate_url(&self, url: &str) -> Result<VideoUrl, JobError> {
                cc_download::validate_url(url).map_err(|e| JobError::Failed(e.to_string()))
            }
            fn fetch_info(
                &self,
                url: &VideoUrl,
                _: &Arc<AtomicBool>,
                _: &mut dyn FnMut(ActivityLine),
            ) -> Result<VideoInfo, JobError> {
                Ok(VideoInfo {
                    id: url.id.clone(),
                    title: "t".into(),
                    duration: None,
                    thumbnail: None,
                })
            }
            fn download(
                &self,
                url: &VideoUrl,
                work_dir: &Path,
                cancel: &Arc<AtomicBool>,
                _: &mut dyn FnMut(cc_download::DlProgress),
                _: &mut dyn FnMut(ActivityLine),
            ) -> Result<PathBuf, JobError> {
                std::fs::write(work_dir.join(format!("{}.f137.mp4.part", url.id)), b"x").unwrap();
                self.work.send(work_dir.to_path_buf()).unwrap();
                // A stuck job ignores the cancel flag for a second.
                let limit = Duration::from_secs(if self.ignore_cancel { 1 } else { 30 });
                let start = Instant::now();
                while !(cancel.load(Ordering::SeqCst) && !self.ignore_cancel) {
                    if start.elapsed() > limit {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                std::thread::sleep(self.cleanup);
                Err(JobError::Cancelled)
            }
            fn probe(
                &self,
                _: &Path,
                _: &mut dyn FnMut(ActivityLine),
            ) -> Result<MediaInfo, JobError> {
                unreachable!()
            }
            fn parse_ranges(&self, _: &str, _: Duration) -> Result<Vec<TimeRange>, JobError> {
                unreachable!()
            }
            fn validate_plan(&self, _: &EditPlan, _: &MediaInfo) -> Result<(), JobError> {
                unreachable!()
            }
            fn file_stem(&self, _: &str, _: &str) -> String {
                unreachable!()
            }
            fn build_jobs(
                &self,
                _: &Path,
                _: &Path,
                _: &str,
                _: &EditPlan,
                _: &MediaInfo,
                _: &Path,
            ) -> Result<Vec<FfmpegJob>, JobError> {
                unreachable!()
            }
            fn run(
                &self,
                _: &FfmpegJob,
                _: &Arc<AtomicBool>,
                _: &mut dyn FnMut(f32, &str),
                _: &mut dyn FnMut(ActivityLine),
            ) -> Result<PathBuf, JobError> {
                unreachable!()
            }
        }

        fn scratch(name: &str) -> PathBuf {
            let d = std::env::temp_dir().join(format!(
                "cc-app-exit-{name}-{}-{:?}",
                std::process::id(),
                Instant::now()
            ));
            std::fs::create_dir_all(&d).unwrap();
            d
        }

        /// Start a job the way `start_job` does; returns the final event
        /// receiver and the work folder the job created.
        fn start(
            slot: &Arc<JobSlot>,
            exit: &ExitControl,
            root: &Path,
            cleanup: Duration,
            ignore_cancel: bool,
        ) -> (
            mpsc::Receiver<ProgressEvent>,
            PathBuf,
            std::thread::JoinHandle<()>,
        ) {
            let (id, cancel) = slot.try_start().unwrap();
            exit.job_started(id);
            let (work_tx, work_rx) = mpsc::channel();
            let (done_tx, done_rx) = mpsc::channel();
            let req = CheckedRequest {
                url: "https://youtu.be/dQw4w9WgXcQ".into(),
                ranges_text: String::new(),
                mode: cc_core::OutputMode::Separate,
                transitions: cc_core::Transitions {
                    fade_in: false,
                    fade_out: false,
                    between: false,
                    duration: Duration::from_millis(500),
                },
                output_dir: root.join("out"),
            };
            let temp_parent = root.join("tmp");
            std::fs::create_dir_all(&temp_parent).unwrap();
            let slot2 = slot.clone();
            let h = std::thread::spawn(move || {
                let p = SlowDownload {
                    cleanup,
                    ignore_cancel,
                    work: work_tx,
                };
                run_guarded(
                    &slot2,
                    id,
                    || {
                        let mut emit = |_: ProgressEvent| {};
                        let mut on_output = |_: &Path| {};
                        let mut env = JobEnv {
                            id,
                            cancel,
                            temp_parent,
                            emit: &mut emit,
                            on_output: &mut on_output,
                            activity: &mut cc_core::activity::discard,
                        };
                        run_job(&p, &req, &mut env)
                    },
                    |last| done_tx.send(last).unwrap(),
                );
            });
            let work = work_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            (done_rx, work, h)
        }

        #[test]
        fn quitting_without_a_job_proceeds() {
            let slot = JobSlot::default();
            let exit = ExitControl::default();
            assert_eq!(exit.request(&slot), ExitDecision::Proceed);
            assert_eq!(exit.request(&slot), ExitDecision::Proceed);
        }

        #[test]
        fn quitting_cancels_the_job_and_waits_for_its_cleanup() {
            let root = scratch("ok");
            let slot = Arc::new(JobSlot::default());
            let exit = ExitControl::default();
            let (done, work, h) = start(&slot, &exit, &root, Duration::from_millis(300), false);
            assert!(work.join("dQw4w9WgXcQ.f137.mp4.part").is_file());

            assert_eq!(exit.request(&slot), ExitDecision::StopJobFirst);
            // A second close/quit while stopping keeps holding.
            assert_eq!(exit.request(&slot), ExitDecision::Hold);
            let t = Instant::now();
            assert!(exit.stop_and_wait(&slot, Duration::from_secs(10)));
            assert!(
                t.elapsed() >= Duration::from_millis(300),
                "waited for the cleanup"
            );
            // The cleanup is complete by the time the wait returns.
            assert!(!work.exists(), "work folder removed: {}", work.display());
            assert!(!slot.is_busy());
            assert_eq!(exit.request(&slot), ExitDecision::Proceed);
            h.join().unwrap();
            assert_eq!(done.recv().unwrap().stage, Stage::Cancelled);
            let leftovers: Vec<_> = std::fs::read_dir(root.join("out"))
                .unwrap()
                .flatten()
                .map(|e| e.file_name())
                .collect();
            assert!(leftovers.is_empty(), "{leftovers:?}");
            std::fs::remove_dir_all(&root).unwrap();
        }

        #[test]
        fn quitting_waits_only_so_long_for_a_stuck_job() {
            let root = scratch("stuck");
            let slot = Arc::new(JobSlot::default());
            let exit = ExitControl::default();
            let (_done, _work, h) = start(&slot, &exit, &root, Duration::ZERO, true);
            assert_eq!(exit.request(&slot), ExitDecision::StopJobFirst);
            let t = Instant::now();
            assert!(!exit.stop_and_wait(&slot, Duration::from_millis(200)));
            assert!(t.elapsed() < Duration::from_secs(5));
            // The app then quits anyway.
            assert_eq!(exit.request(&slot), ExitDecision::Proceed);
            h.join().unwrap();
            std::fs::remove_dir_all(&root).unwrap();
        }
    }
}
