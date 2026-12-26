//! yt-dlp's info JSON from the look-up when the user pressed Load, kept for a short while so
//! the job and its download use it instead of asking YouTube about the same video again
//! (DESIGN.md "Pipeline"). Every extra look-up costs 15–20 s on a slow Mac, and YouTube's bot
//! check gets more likely with each one.
//!
//! The files live in one private folder (`clipcutter-info-<random>`, 0700 on unix) in the temp
//! folder, one `<id>.json` per video (0600). The fetch times are kept in memory only, so a
//! file from an earlier run of the app is never used. The folder is removed when the cache is
//! dropped or [`InfoCache::clear`]ed (app exit), and by the startup sweep after a crash.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::{parse_info, remove_file_retry, write_private, VideoInfo, VideoUrl, MAX_INFO_JSON};

/// How long a saved look-up is used. YouTube's stream links in it expire after a few hours
/// (usually six); this stays well under that.
pub const INFO_MAX_AGE: Duration = Duration::from_secs(30 * 60);

/// Name of the cache folder in the temp folder: this prefix and 12 random letters/digits.
pub const INFO_DIR_PREFIX: &str = "clipcutter-info-";

/// A saved look-up that is still fresh.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedInfo {
    pub info: VideoInfo,
    /// yt-dlp's whole `--dump-single-json` output.
    pub json: String,
    /// How long ago it was fetched.
    pub age: Duration,
}

#[derive(Default)]
struct Inner {
    dir: Option<tempfile::TempDir>,
    /// Video id -> when its JSON was fetched.
    fetched: HashMap<String, Instant>,
    /// The JSON a starting job took ([`InfoCache::get_for_job`]): video id and JSON, until
    /// its download takes it.
    job: Option<(String, String)>,
}

pub struct InfoCache {
    root: PathBuf,
    max_age: Duration,
    inner: Mutex<Inner>,
}

impl Default for InfoCache {
    /// In the OS temp folder, like the job work folders.
    fn default() -> Self {
        Self::new(std::env::temp_dir())
    }
}

impl InfoCache {
    /// The folder is created in `root` on the first [`put`](Self::put).
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            max_age: INFO_MAX_AGE,
            inner: Mutex::new(Inner::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The cache folder, if it was created.
    pub fn dir(&self) -> Option<PathBuf> {
        self.lock().dir.as_ref().map(|d| d.path().to_path_buf())
    }

    /// Keep `json` (yt-dlp's output for `url`). Refused if it is larger than the info
    /// look-up's own output limit.
    pub fn put(&self, url: &VideoUrl, json: &str) -> std::io::Result<()> {
        self.put_at(url, json, Instant::now())
    }

    fn put_at(&self, url: &VideoUrl, json: &str, now: Instant) -> std::io::Result<()> {
        if json.len() > MAX_INFO_JSON {
            return Err(std::io::Error::other("the video info is too large to keep"));
        }
        let mut g = self.lock();
        self.drop_expired(&mut g, now);
        if g.dir.as_ref().is_none_or(|d| !d.path().is_dir()) {
            g.dir = Some(private_dir(&self.root)?);
        }
        let file = file_in(g.dir.as_ref().map(|d| d.path()), &url.id).expect("dir set above");
        // Not fresh while it is being replaced.
        g.fetched.remove(&url.id);
        write_private(&file, json)?;
        g.fetched.insert(url.id.clone(), now);
        Ok(())
    }

    /// The saved look-up for `url`, if it is younger than 30 minutes, its file is still
    /// there, not too large, and is yt-dlp's info for exactly this video.
    pub fn get(&self, url: &VideoUrl) -> Option<CachedInfo> {
        self.get_at(url, Instant::now())
    }

    fn get_at(&self, url: &VideoUrl, now: Instant) -> Option<CachedInfo> {
        let mut g = self.lock();
        self.drop_expired(&mut g, now);
        let at = *g.fetched.get(&url.id)?;
        let file = file_in(g.dir.as_ref().map(|d| d.path()), &url.id)?;
        let found = read_capped(&file).and_then(|json| {
            let info = parse_info(&json, url).ok()?;
            Some(CachedInfo {
                info,
                json,
                age: now.saturating_duration_since(at),
            })
        });
        if found.is_none() {
            // Missing, too big or unreadable: forget it, so the next job fetches again.
            g.fetched.remove(&url.id);
            let _ = remove_file_retry(&file);
        }
        found
    }

    /// [`get`](Self::get) for a job that skips its own look-up: the JSON is also held for
    /// that job's download ([`take_for_job`](Self::take_for_job)), so the download uses
    /// exactly this look-up even if it has meanwhile passed the 30-minute mark.
    pub fn get_for_job(&self, url: &VideoUrl) -> Option<CachedInfo> {
        let found = self.get(url);
        self.lock().job = found.as_ref().map(|c| (url.id.clone(), c.json.clone()));
        found
    }

    /// The JSON [`get_for_job`](Self::get_for_job) held for `url`, once.
    pub fn take_for_job(&self, url: &VideoUrl) -> Option<String> {
        let mut g = self.lock();
        match g.job.take() {
            Some((id, json)) if id == url.id => Some(json),
            _ => None,
        }
    }

    /// The JSON [`get_for_job`](Self::get_for_job) held for `url`, left held (the parts
    /// download uses it; a whole-video download after it still takes it).
    pub fn held_for_job(&self, url: &VideoUrl) -> Option<String> {
        match &self.lock().job {
            Some((id, json)) if *id == url.id => Some(json.clone()),
            _ => None,
        }
    }

    /// Forget the saved look-up for `url` (e.g. its stream links did not work).
    pub fn remove(&self, url: &VideoUrl) {
        let mut g = self.lock();
        g.fetched.remove(&url.id);
        if let Some(f) = file_in(g.dir.as_ref().map(|d| d.path()), &url.id) {
            let _ = remove_file_retry(&f);
        }
    }

    /// Remove every saved look-up and the folder (app exit).
    pub fn clear(&self) {
        let mut g = self.lock();
        g.fetched.clear();
        g.job = None;
        if let Some(d) = g.dir.take() {
            let p = d.path().to_path_buf();
            if d.close().is_err() {
                let _ = crate::remove_dir_all_retry(&p);
            }
        }
    }

    fn drop_expired(&self, g: &mut Inner, now: Instant) {
        let max = self.max_age;
        let dir = g.dir.as_ref().map(|d| d.path().to_path_buf());
        g.fetched.retain(|id, at| {
            let fresh = now.saturating_duration_since(*at) < max;
            if !fresh {
                if let Some(f) = file_in(dir.as_deref(), id) {
                    let _ = remove_file_retry(&f);
                }
            }
            fresh
        });
    }
}

impl Drop for InfoCache {
    fn drop(&mut self) {
        self.clear();
    }
}

/// `<dir>/<id>.json`. The id is a validated 11-character video id, so it is a plain name.
fn file_in(dir: Option<&Path>, id: &str) -> Option<PathBuf> {
    Some(dir?.join(format!("{id}.json")))
}

/// A new `clipcutter-info-<random>` folder in `root`, private like the job work folders
/// (0700 on unix; on Windows the per-user temp folder's access rules).
fn private_dir(root: &Path) -> std::io::Result<tempfile::TempDir> {
    let mut b = tempfile::Builder::new();
    b.prefix(INFO_DIR_PREFIX).rand_bytes(12);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        b.permissions(std::fs::Permissions::from_mode(0o700));
    }
    b.tempdir_in(root)
}

/// The file's text if it is a regular file (not a link) of at most `MAX_INFO_JSON` bytes.
fn read_capped(p: &Path) -> Option<String> {
    let m = p.symlink_metadata().ok()?;
    if !m.file_type().is_file() || m.len() > MAX_INFO_JSON as u64 {
        return None;
    }
    let text = std::fs::read_to_string(p).ok()?;
    (text.len() <= MAX_INFO_JSON).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate_url;

    fn url(id: &str) -> VideoUrl {
        validate_url(&format!("https://youtu.be/{id}")).unwrap()
    }

    fn json(id: &str) -> String {
        format!(
            r#"{{"id": "{id}", "title": "T {id}", "duration": 12.5, "_type": "video", "formats": []}}"#
        )
    }

    const A: &str = "AAAAAAAAAAA";
    const B: &str = "BBBBBBBBBBB";

    #[test]
    fn fresh_entry_is_returned_with_its_age() {
        let root = tempfile::tempdir().unwrap();
        let c = InfoCache::new(root.path());
        assert!(c.dir().is_none(), "no folder before the first put");
        let t0 = Instant::now();
        c.put_at(&url(A), &json(A), t0).unwrap();
        let got = c.get_at(&url(A), t0 + Duration::from_secs(42)).unwrap();
        assert_eq!(got.info.id, A);
        assert_eq!(got.info.title, format!("T {A}"));
        assert_eq!(got.json, json(A));
        assert_eq!(got.age, Duration::from_secs(42));
        // A private folder with the exact sweep name, a private file.
        let dir = c.dir().unwrap();
        let name = dir.file_name().unwrap().to_str().unwrap();
        let rest = name.strip_prefix(INFO_DIR_PREFIX).unwrap();
        assert_eq!(rest.len(), 12, "{name}");
        assert!(rest.bytes().all(|b| b.is_ascii_alphanumeric()), "{name}");
        assert_eq!(dir.parent(), Some(root.path()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(mode(&dir.join(format!("{A}.json"))), 0o600);
        }
    }

    #[test]
    fn stale_entry_is_not_used_and_its_file_is_removed() {
        let root = tempfile::tempdir().unwrap();
        let c = InfoCache::new(root.path());
        let t0 = Instant::now();
        c.put_at(&url(A), &json(A), t0).unwrap();
        let file = c.dir().unwrap().join(format!("{A}.json"));
        assert!(c
            .get_at(&url(A), t0 + INFO_MAX_AGE - Duration::from_secs(1))
            .is_some());
        assert!(c.get_at(&url(A), t0 + INFO_MAX_AGE).is_none());
        assert!(!file.exists());
        // Gone for good, even if asked "earlier" again.
        assert!(c.get_at(&url(A), t0).is_none());
    }

    /// QA: a job that took the saved look-up at 29:59 must not lose it to the 30-minute
    /// limit before its download starts.
    #[test]
    fn a_job_keeps_the_look_up_it_took() {
        let root = tempfile::tempdir().unwrap();
        let c = InfoCache::new(root.path());
        c.put(&url(A), &json(A)).unwrap();
        assert!(c.take_for_job(&url(A)).is_none(), "nothing taken yet");
        let got = c.get_for_job(&url(A)).unwrap();
        // The file expires meanwhile ...
        assert!(c.get_at(&url(A), Instant::now() + INFO_MAX_AGE).is_none());
        // ... the job still has its JSON, once, and only for its own video.
        assert!(c.take_for_job(&url(B)).is_none());
        assert!(
            c.take_for_job(&url(A)).is_none(),
            "a take for another video drops it"
        );
        c.put(&url(A), &json(A)).unwrap();
        c.get_for_job(&url(A)).unwrap();
        // The parts download looks at it without taking it, past the 30 minutes too.
        assert!(c.get_at(&url(A), Instant::now() + INFO_MAX_AGE).is_none());
        assert_eq!(c.held_for_job(&url(B)), None);
        assert_eq!(c.held_for_job(&url(A)), Some(got.json.clone()));
        assert_eq!(c.take_for_job(&url(A)), Some(got.json));
        assert!(c.take_for_job(&url(A)).is_none());
        // Nothing saved: nothing held.
        assert!(c.get_for_job(&url(B)).is_none());
        assert!(c.take_for_job(&url(B)).is_none());
    }

    #[test]
    fn other_video_is_not_returned() {
        let root = tempfile::tempdir().unwrap();
        let c = InfoCache::new(root.path());
        c.put(&url(A), &json(A)).unwrap();
        assert!(c.get(&url(B)).is_none());
        // A file whose JSON names another video is not used for this one.
        c.put(&url(B), &json(A)).unwrap();
        assert!(c.get(&url(B)).is_none());
        assert!(c.get(&url(A)).is_some());
    }

    #[test]
    fn too_big_is_refused_and_not_read() {
        let root = tempfile::tempdir().unwrap();
        let c = InfoCache::new(root.path());
        let big = format!("{}{}", json(A), " ".repeat(MAX_INFO_JSON));
        assert!(c.put(&url(A), &big).is_err());
        assert!(c.get(&url(A)).is_none());
        // A file that grew past the limit after it was saved is not read either.
        c.put(&url(A), &json(A)).unwrap();
        let file = c.dir().unwrap().join(format!("{A}.json"));
        std::fs::write(&file, &big).unwrap();
        assert!(c.get(&url(A)).is_none());
        assert!(!file.exists());
    }

    #[test]
    fn missing_file_is_a_miss() {
        let root = tempfile::tempdir().unwrap();
        let c = InfoCache::new(root.path());
        c.put(&url(A), &json(A)).unwrap();
        std::fs::remove_file(c.dir().unwrap().join(format!("{A}.json"))).unwrap();
        assert!(c.get(&url(A)).is_none());
        // The whole folder removed (e.g. by a sweep): the next put makes a new one.
        std::fs::remove_dir_all(c.dir().unwrap()).unwrap();
        c.put(&url(A), &json(A)).unwrap();
        assert!(c.get(&url(A)).is_some());
    }

    #[test]
    fn remove_clear_and_drop_delete_the_files() {
        let root = tempfile::tempdir().unwrap();
        let c = InfoCache::new(root.path());
        c.put(&url(A), &json(A)).unwrap();
        c.put(&url(B), &json(B)).unwrap();
        c.remove(&url(A));
        assert!(c.get(&url(A)).is_none());
        assert!(c.get(&url(B)).is_some());
        let dir = c.dir().unwrap();
        c.clear();
        assert!(!dir.exists());
        assert!(c.get(&url(B)).is_none());
        c.put(&url(B), &json(B)).unwrap();
        let dir = c.dir().unwrap();
        drop(c);
        assert!(!dir.exists());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }
}
