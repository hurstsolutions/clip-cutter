//! App state that the Tauri commands share, kept free of Tauri types so it can
//! be unit tested: the output-folder allowlist, the sidecar cache and the
//! panic-proof job runner, the yt-dlp update check and stopping a running job when the app quits.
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
    /// updatable yt-dlp version folders, which must never overlap with an update.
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

    /// After an update: run the new version folder's launcher from now on.
    pub fn set_ytdlp_path(&self, p: std::path::PathBuf) {
        if let Some(t) = lock(&self.tools).as_mut() {
            t.ytdlp = p;
        }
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

// ---------- is a newer yt-dlp out? ----------

/// How long a successful check is reused.
pub const UPDATE_CHECK_MAX_AGE: Duration = Duration::from_secs(6 * 3600);
/// How long a failed check is reused: being offline at startup should not hide an update
/// for six hours.
pub const FAILED_CHECK_MAX_AGE: Duration = Duration::from_secs(30 * 60);

pub const NOT_UPDATABLE: &str =
    "yt-dlp cannot be updated: ClipCutter runs the bundled copy because its version folder in the app data folder could not be prepared (see the log).";

/// The `check_ytdlp_update` payload.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheck {
    /// The version of the yt-dlp the app runs, if known.
    pub current: Option<String>,
    /// The latest stable release on GitHub, if the check worked.
    pub latest: Option<String>,
    /// Both versions known, `latest` newer than `current`, and the copy can be updated.
    pub update_available: bool,
    /// When GitHub was asked, ms since 1970 (UTC).
    pub checked_at: u64,
    /// Why there is no answer (or why the update cannot be installed).
    pub error: Option<String>,
}

impl UpdateCheck {
    /// The result of asking GitHub (`latest`) for a copy at version `current`.
    pub fn evaluate(
        current: Option<String>,
        latest: Result<String, String>,
        updatable: bool,
        checked_at: u64,
    ) -> Self {
        let (latest, mut error) = match latest {
            Ok(v) => (Some(v), None),
            Err(e) => (None, Some(e)),
        };
        let newer = match (&latest, &current) {
            (Some(l), Some(c)) => cc_download::is_newer(l, c),
            _ => false,
        };
        if error.is_none() && current.is_none() {
            error = Some("the version of the yt-dlp copy is not known".into());
        }
        if !updatable {
            error = Some(NOT_UPDATABLE.into());
        }
        UpdateCheck {
            current,
            latest,
            update_available: newer && updatable,
            checked_at,
            error,
        }
    }

    /// The same answer for the copy now at `current` (after an update), without asking again.
    pub fn for_version(&self, current: Option<String>, updatable: bool) -> Self {
        match &self.latest {
            Some(l) => Self::evaluate(current, Ok(l.clone()), updatable, self.checked_at),
            None => Self {
                current,
                ..self.clone()
            },
        }
    }

    fn max_age(&self) -> Duration {
        if self.latest.is_some() {
            UPDATE_CHECK_MAX_AGE
        } else {
            FAILED_CHECK_MAX_AGE
        }
    }
}

/// The last update check, reused while it is fresh and the copy's version is unchanged.
#[derive(Default)]
pub struct UpdateCheckCache {
    last: Mutex<Option<(UpdateCheck, Instant)>>,
    /// Held while GitHub is asked, so two callers do not both ask.
    asking: Mutex<()>,
}

impl UpdateCheckCache {
    /// The cached check if it is still fresh at `now` and was made for version `current`.
    pub fn fresh(&self, current: Option<&str>, now: Instant) -> Option<UpdateCheck> {
        let last = lock(&self.last);
        let (c, at) = last.as_ref()?;
        (now.saturating_duration_since(*at) < c.max_age() && c.current.as_deref() == current)
            .then(|| c.clone())
    }

    /// The last check, however old.
    pub fn last(&self) -> Option<UpdateCheck> {
        lock(&self.last).as_ref().map(|(c, _)| c.clone())
    }

    pub fn store(&self, c: UpdateCheck, now: Instant) {
        *lock(&self.last) = Some((c, now));
    }

    /// The fresh check for `current`, or `ask()` (one caller at a time) and keep its answer.
    pub fn get_or_check(
        &self,
        current: Option<&str>,
        now: impl Fn() -> Instant,
        ask: impl FnOnce() -> UpdateCheck,
    ) -> UpdateCheck {
        if let Some(c) = self.fresh(current, now()) {
            return c;
        }
        let _one = lock(&self.asking);
        // Someone else may have asked while this caller waited.
        if let Some(c) = self.fresh(current, now()) {
            return c;
        }
        let c = ask();
        self.store(c.clone(), now());
        c
    }

    /// A fresh check that says the copy at `current` is already the latest, if there is one.
    pub fn says_up_to_date(&self, current: Option<&str>, now: Instant) -> Option<UpdateCheck> {
        self.fresh(current, now)
            .filter(|c| c.latest.is_some() && c.current.is_some() && !c.update_available)
    }

    /// After an update: the copy is at `current` now. Keep the known latest version (and
    /// its age) so the button goes away without asking GitHub again.
    pub fn after_update(&self, current: Option<String>, updatable: bool) {
        let mut last = lock(&self.last);
        if let Some((c, _)) = last.as_mut() {
            *c = c.for_version(current, updatable);
        }
    }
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
            ytdlp_problem: None,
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

    fn check(current: &str, latest: Result<&str, &str>) -> UpdateCheck {
        UpdateCheck::evaluate(
            Some(current.into()),
            latest.map(str::to_string).map_err(str::to_string),
            true,
            1_734_600_000_000,
        )
    }

    #[test]
    fn update_is_available_only_when_latest_is_newer() {
        let c = check("2026.11.01", Ok("2026.12.12"));
        assert!(c.update_available);
        assert_eq!(c.error, None);
        assert!(!check("2026.12.12", Ok("2026.12.12")).update_available);
        // A nightly copy is newer than the latest stable.
        assert!(!check("2026.12.12.232415", Ok("2026.12.12")).update_available);
        let failed = check("2026.11.01", Err("cannot reach GitHub"));
        assert!(!failed.update_available);
        assert_eq!(failed.latest, None);
        assert_eq!(failed.error.as_deref(), Some("cannot reach GitHub"));
        // Current version unknown: nothing to compare.
        let c = UpdateCheck::evaluate(None, Ok("2026.12.12".into()), true, 1);
        assert!(!c.update_available);
        assert!(c.error.is_some());
        // Not writable: never offered, and the reason is given.
        let c = UpdateCheck::evaluate(Some("2026.11.01".into()), Ok("2026.12.12".into()), false, 1);
        assert!(!c.update_available);
        assert_eq!(c.latest.as_deref(), Some("2026.12.12"));
        assert_eq!(c.error.as_deref(), Some(NOT_UPDATABLE));
    }

    #[test]
    fn update_check_payload_is_camel_case() {
        let v = serde_json::to_value(check("2026.11.01", Ok("2026.12.12"))).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "current": "2026.11.01",
                "latest": "2026.12.12",
                "updateAvailable": true,
                "checkedAt": 1_734_600_000_000u64,
                "error": null
            })
        );
    }

    #[test]
    fn update_checks_are_cached_for_six_hours_per_version() {
        let cache = UpdateCheckCache::default();
        let t0 = Instant::now();
        let hour = Duration::from_secs(3600);
        let asked = AtomicUsize::new(0);
        let ask = |c: UpdateCheck| {
            let asked = &asked;
            move || {
                asked.fetch_add(1, Ordering::SeqCst);
                c
            }
        };
        let old = Some("2026.11.01");
        let r = cache.get_or_check(old, || t0, ask(check("2026.11.01", Ok("2026.12.12"))));
        assert!(r.update_available);
        let r = cache.get_or_check(old, || t0 + 5 * hour, || panic!("cached"));
        assert!(r.update_available);
        assert!(cache.says_up_to_date(old, t0).is_none());
        // Six hours later: ask again.
        cache.get_or_check(
            old,
            || t0 + 6 * hour,
            ask(check("2026.11.01", Ok("2026.12.12"))),
        );
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        // The copy changed (updated elsewhere): the cached answer is not reused.
        let new = Some("2026.12.12");
        cache.get_or_check(
            new,
            || t0 + 6 * hour,
            ask(check("2026.12.12", Ok("2026.12.12"))),
        );
        assert_eq!(asked.load(Ordering::SeqCst), 3);
        assert!(cache.says_up_to_date(new, t0 + 6 * hour).is_some());
        assert!(cache.says_up_to_date(new, t0 + 12 * hour).is_none());
    }

    #[test]
    fn failed_checks_are_retried_sooner() {
        let cache = UpdateCheckCache::default();
        let t0 = Instant::now();
        let v = Some("2026.11.01");
        cache.store(check("2026.11.01", Err("offline")), t0);
        assert!(cache.fresh(v, t0 + Duration::from_secs(60)).is_some());
        assert!(cache.fresh(v, t0 + FAILED_CHECK_MAX_AGE).is_none());
        // A failed check never says "up to date", so it never blocks an update.
        assert!(cache.says_up_to_date(v, t0).is_none());
        assert_eq!(cache.last().unwrap().error.as_deref(), Some("offline"));
    }

    #[test]
    fn after_an_update_the_button_goes_away_without_asking_again() {
        let cache = UpdateCheckCache::default();
        let t0 = Instant::now();
        cache.store(check("2026.11.01", Ok("2026.12.12")), t0);
        cache.after_update(Some("2026.12.12".into()), true);
        let r = cache.get_or_check(Some("2026.12.12"), || t0, || panic!("must not ask again"));
        assert!(!r.update_available);
        assert_eq!(r.latest.as_deref(), Some("2026.12.12"));
        assert_eq!(r.checked_at, 1_734_600_000_000);
        assert!(cache.says_up_to_date(Some("2026.12.12"), t0).is_some());
        // Nothing cached yet: nothing to refresh.
        let empty = UpdateCheckCache::default();
        empty.after_update(Some("2026.12.12".into()), true);
        assert!(empty.last().is_none());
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
                sections_only: false,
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
