//! App state that the Tauri commands share, kept free of Tauri types so it can
//! be unit tested: the output-folder allowlist, the sidecar cache and the
//! panic-proof job runner.
use std::collections::HashSet;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Mutex, MutexGuard};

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
/// not make the app write anywhere it likes.
#[derive(Default)]
pub struct OutputDirs(Mutex<HashSet<String>>);

impl OutputDirs {
    pub fn allow(&self, dir: &str) {
        lock(&self.0).insert(dir.trim().to_string());
    }

    pub fn check(&self, dir: &str) -> Result<(), String> {
        if lock(&self.0).contains(dir.trim()) {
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
        assert!(d.check(" /tmp/picked ").is_ok());
        assert_eq!(d.check("/etc").unwrap_err(), OUTPUT_DIR_NOT_ALLOWED);
        assert!(d.check("/tmp/picked/../../etc").is_err());
        assert!(d.check("/tmp/picked/sub").is_err());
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
}
