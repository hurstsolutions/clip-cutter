//! The one preview download that may run (for the "Pick on video" tab), so a job, a yt-dlp
//! update or a look-up can stop it and wait until its yt-dlp has exited: only one yt-dlp
//! runs at a time, and a real job always comes first.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// How long a job, an update or a look-up waits for a stopped preview's yt-dlp to exit.
pub const STOP_WAIT: Duration = Duration::from_secs(10);

pub const BUSY: &str = "A preview is already loading.";

struct Running {
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
pub struct PreviewSlot {
    active: Mutex<Option<Running>>,
    idle: Condvar,
}

/// Holds the slot while a preview downloads; frees it when dropped.
pub struct PreviewRun<'a> {
    slot: &'a PreviewSlot,
    pub cancel: Arc<AtomicBool>,
}

impl Drop for PreviewRun<'_> {
    fn drop(&mut self) {
        let mut a = self.slot.lock();
        if a.as_ref()
            .is_some_and(|r| Arc::ptr_eq(&r.cancel, &self.cancel))
        {
            *a = None;
        }
        self.slot.idle.notify_all();
    }
}

impl PreviewSlot {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Running>> {
        self.active.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reserve the slot for a preview download, with a fresh cancel flag.
    pub fn try_start(&self) -> Result<PreviewRun<'_>, String> {
        let mut a = self.lock();
        if a.is_some() {
            return Err(BUSY.into());
        }
        let cancel = Arc::new(AtomicBool::new(false));
        *a = Some(Running {
            cancel: cancel.clone(),
        });
        Ok(PreviewRun { slot: self, cancel })
    }

    #[cfg(test)]
    fn is_busy(&self) -> bool {
        self.lock().is_some()
    }

    /// Ask the running preview (if any) to stop. Returns whether one was running.
    pub fn cancel(&self) -> bool {
        let a = self.lock();
        if let Some(r) = a.as_ref() {
            r.cancel.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    /// Stop the running preview and wait (at most `max`) until its yt-dlp has exited.
    /// Returns true when no preview runs any more.
    pub fn stop_and_wait(&self, max: Duration) -> bool {
        let deadline = Instant::now() + max;
        let mut a = self.lock();
        loop {
            match a.as_ref() {
                None => return true,
                Some(r) => r.cancel.store(true, Ordering::SeqCst),
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            a = self
                .idle
                .wait_timeout(a, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_preview_at_a_time() {
        let s = PreviewSlot::default();
        let run = s.try_start().unwrap();
        assert!(s.is_busy());
        assert_eq!(s.try_start().err().as_deref(), Some(BUSY));
        assert!(!run.cancel.load(Ordering::SeqCst));
        assert!(s.cancel());
        assert!(run.cancel.load(Ordering::SeqCst));
        drop(run);
        assert!(!s.is_busy());
        assert!(!s.cancel());
        let again = s.try_start().unwrap();
        assert!(!again.cancel.load(Ordering::SeqCst), "a fresh flag");
    }

    #[test]
    fn stop_and_wait_returns_once_the_preview_ended() {
        let s = Arc::new(PreviewSlot::default());
        assert!(s.stop_and_wait(Duration::ZERO), "nothing runs");
        let (tx, rx) = std::sync::mpsc::channel();
        let s2 = s.clone();
        let t = std::thread::spawn(move || {
            let run = s2.try_start().unwrap();
            tx.send(()).unwrap();
            // The preview's yt-dlp notices the flag and exits.
            while !run.cancel.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(50));
        });
        rx.recv().unwrap();
        let started = Instant::now();
        assert!(s.stop_and_wait(Duration::from_secs(5)));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(!s.is_busy());
        t.join().unwrap();
    }

    #[test]
    fn stop_and_wait_gives_up_after_the_limit() {
        let s = PreviewSlot::default();
        let run = s.try_start().unwrap();
        assert!(!s.stop_and_wait(Duration::from_millis(30)));
        assert!(run.cancel.load(Ordering::SeqCst));
    }
}
