//! The log file `<app log dir>/clipcutter.log`: every activity event, one line each, capped
//! at 2 MB and rotated once to `clipcutter.log.1` (DESIGN.md "Activity log").
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const LOG_NAME: &str = "clipcutter.log";
pub const ROTATED_NAME: &str = "clipcutter.log.1";
/// The current file is rotated before it would grow past this.
pub const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
/// What `read_log` returns at most.
pub const READ_TAIL_BYTES: u64 = 200 * 1024;

struct Open {
    file: File,
    len: u64,
}

/// Appends lines to the log file. Writing errors are ignored (a log must never stop a job);
/// the file is reopened on the next line.
pub struct LogFile {
    dir: PathBuf,
    max_bytes: u64,
    open: Mutex<Option<Open>>,
}

impl LogFile {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self::with_limit(dir, MAX_LOG_BYTES)
    }

    pub fn with_limit(dir: impl Into<PathBuf>, max_bytes: u64) -> Self {
        Self {
            dir: dir.into(),
            max_bytes,
            open: Mutex::new(None),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(LOG_NAME)
    }

    pub fn rotated_path(&self) -> PathBuf {
        self.dir.join(ROTATED_NAME)
    }

    fn open_file(&self) -> std::io::Result<Open> {
        std::fs::create_dir_all(&self.dir)?;
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path())?;
        let len = file.metadata()?.len();
        Ok(Open { file, len })
    }

    /// Append one line (a newline is added).
    pub fn append(&self, line: &str) {
        let mut guard = self.open.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = line.len() as u64 + 1;
        if guard.is_none() {
            *guard = self.open_file().ok();
        }
        if guard
            .as_ref()
            .is_some_and(|o| o.len > 0 && o.len + bytes > self.max_bytes)
        {
            *guard = None;
            let _ = std::fs::rename(self.path(), self.rotated_path());
            *guard = self.open_file().ok();
        }
        let Some(o) = guard.as_mut() else { return };
        let mut buf = String::with_capacity(line.len() + 1);
        buf.push_str(line);
        buf.push('\n');
        if o.file.write_all(buf.as_bytes()).is_ok() {
            o.len += bytes;
        } else {
            // Reopen next time (the file may have been deleted or the drive is full).
            *guard = None;
        }
    }

    /// The last `max` bytes of the log (the rotated file first, then the current one),
    /// starting at a whole line.
    pub fn read_tail(&self, max: u64) -> String {
        let mut parts: Vec<u8> = Vec::new();
        let cur_len = std::fs::metadata(self.path()).map(|m| m.len()).unwrap_or(0);
        if cur_len < max {
            parts.extend(read_last(&self.rotated_path(), max - cur_len));
        }
        parts.extend(read_last(&self.path(), max));
        let text = String::from_utf8_lossy(&parts).into_owned();
        let total = cur_len
            + std::fs::metadata(self.rotated_path())
                .map(|m| m.len())
                .unwrap_or(0);
        if total > max {
            // Started mid-line: drop the partial first line.
            match text.find('\n') {
                Some(i) => text[i + 1..].to_string(),
                None => text,
            }
        } else {
            text
        }
    }

    /// The last `n` lines of the log.
    pub fn last_lines(&self, n: usize) -> Vec<String> {
        let text = self.read_tail(READ_TAIL_BYTES);
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(n)..]
            .iter()
            .map(|l| l.to_string())
            .collect()
    }
}

/// Up to the last `max` bytes of `path` (nothing if it cannot be read).
fn read_last(path: &Path, max: u64) -> Vec<u8> {
    let Ok(mut f) = File::open(path) else {
        return Vec::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(max);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    let _ = f.take(max).read_to_end(&mut buf);
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_and_rotates_once() {
        let dir = tempfile::tempdir().unwrap();
        let log = LogFile::with_limit(dir.path().join("logs"), 100);
        for i in 0..30 {
            log.append(&format!("line {i:02} xxxxxxxx"));
        }
        let cur = std::fs::read_to_string(log.path()).unwrap();
        let old = std::fs::read_to_string(log.rotated_path()).unwrap();
        assert!(cur.len() <= 100 && old.len() <= 100, "{cur:?} {old:?}");
        assert!(cur.ends_with("line 29 xxxxxxxx\n"));
        // Exactly two files: rotated once, the older rotation replaced.
        let n = std::fs::read_dir(log.dir()).unwrap().count();
        assert_eq!(n, 2);
        // Lines are whole and in order across both files.
        let all = log.read_tail(10_000);
        let nums: Vec<u32> = all.lines().map(|l| l[5..7].parse().unwrap()).collect();
        assert!(nums.windows(2).all(|w| w[1] == w[0] + 1), "{nums:?}");
        assert_eq!(*nums.last().unwrap(), 29);
    }

    #[test]
    fn tail_starts_at_a_whole_line() {
        let dir = tempfile::tempdir().unwrap();
        let log = LogFile::new(dir.path());
        for i in 0..100 {
            log.append(&format!("entry {i}"));
        }
        let t = log.read_tail(50);
        assert!(t.len() <= 50);
        assert!(t.starts_with("entry "), "{t:?}");
        assert!(t.ends_with("entry 99\n"));
        assert_eq!(log.last_lines(2), ["entry 98", "entry 99"]);
        assert_eq!(LogFile::new(dir.path().join("none")).read_tail(10), "");
    }

    #[test]
    fn survives_a_deleted_file() {
        let dir = tempfile::tempdir().unwrap();
        let log = LogFile::new(dir.path());
        log.append("a");
        std::fs::remove_file(log.path()).unwrap();
        log.append("b");
        // On unix the open handle still writes to the deleted file; a later rotation or
        // restart recovers. Either way nothing panics.
        log.append("c");
    }
}
