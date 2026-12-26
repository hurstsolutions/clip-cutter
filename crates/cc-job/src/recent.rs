//! The output folders the user used most recently, remembered in the app data folder so the
//! startup sweep ([`crate::sweep_stale`]) can also clean leftovers of a crashed job in a
//! folder that is not the default one.
//!
//! `<app data>/recent-output-folders.json`: `{ "schema": 1, "folders": [ "...", ... ] }`,
//! newest first, at most [`MAX_RECENT`], absolute paths only. Written in place (a torn file
//! after a crash only loses the list); anything unreadable counts as an empty list.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const RECENT_FILE: &str = "recent-output-folders.json";
pub const MAX_RECENT: usize = 10;
/// A longer file is not ours (10 paths are far smaller): ignored.
const MAX_FILE_BYTES: u64 = 64 * 1024;

#[derive(Serialize, Deserialize)]
struct Recent {
    schema: u32,
    folders: Vec<PathBuf>,
}

/// The remembered folders, newest first (at most [`MAX_RECENT`], absolute, no duplicates).
pub fn recent_output_dirs(data_dir: &Path) -> Vec<PathBuf> {
    let p = data_dir.join(RECENT_FILE);
    let small = p
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= MAX_FILE_BYTES);
    if !small {
        return Vec::new();
    }
    let Some(r) = std::fs::read(&p)
        .ok()
        .and_then(|b| serde_json::from_slice::<Recent>(&b).ok())
        .filter(|r| r.schema == 1)
    else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = Vec::new();
    for f in r.folders {
        if f.is_absolute() && !out.contains(&f) && out.len() < MAX_RECENT {
            out.push(f);
        }
    }
    out
}

/// Put `dir` first in the list (dropping the oldest beyond [`MAX_RECENT`]). A relative path
/// is ignored.
pub fn remember_output_dir(data_dir: &Path, dir: &Path) -> std::io::Result<()> {
    if !dir.is_absolute() {
        return Ok(());
    }
    let mut folders = recent_output_dirs(data_dir);
    folders.retain(|f| f != dir);
    folders.insert(0, dir.to_path_buf());
    folders.truncate(MAX_RECENT);
    std::fs::create_dir_all(data_dir)?;
    let text =
        serde_json::to_vec_pretty(&Recent { schema: 1, folders }).map_err(std::io::Error::other)?;
    std::fs::write(data_dir.join(RECENT_FILE), text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_newest_ten_without_duplicates() {
        let d = tempfile::tempdir().unwrap();
        assert!(recent_output_dirs(d.path()).is_empty());
        let base = d.path().join("out");
        for i in 0..12 {
            remember_output_dir(d.path(), &base.join(i.to_string())).unwrap();
        }
        remember_output_dir(d.path(), &base.join("5")).unwrap();
        remember_output_dir(d.path(), Path::new("relative/dir")).unwrap();
        let r = recent_output_dirs(d.path());
        assert_eq!(r.len(), MAX_RECENT);
        assert_eq!(r[0], base.join("5"));
        assert_eq!(r[1], base.join("11"));
        assert!(!r.contains(&base.join("0")) && !r.contains(&base.join("1")));
        assert_eq!(r.iter().filter(|p| **p == base.join("5")).count(), 1);
    }

    #[test]
    fn bad_files_are_an_empty_list() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join(RECENT_FILE);
        for bad in [
            &b"{"[..],
            br#"{"schema":2,"folders":["/x"]}"#,
            br#"{"schema":1,"folders":["rel"]}"#,
        ] {
            std::fs::write(&f, bad).unwrap();
            assert!(recent_output_dirs(d.path()).is_empty());
        }
        std::fs::write(&f, vec![b' '; MAX_FILE_BYTES as usize + 1]).unwrap();
        assert!(recent_output_dirs(d.path()).is_empty());
        // A torn file is replaced by the next remember.
        std::fs::write(&f, b"{\"sche").unwrap();
        let abs = d.path().join("o");
        remember_output_dir(d.path(), &abs).unwrap();
        assert_eq!(recent_output_dirs(d.path()), vec![abs]);
    }
}
