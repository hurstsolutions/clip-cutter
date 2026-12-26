//! Disk space: the free-space check before processing, and removing leftovers of jobs that
//! were killed (crash, power loss) before they could clean up.
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use cc_core::DiskUse;

/// Start of every message about a full drive (`user_error` shows these as they are).
pub const DISK_FULL_PREFIX: &str = "Not enough free disk space";

/// "1.2 GB", "350 MB".
fn human(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let mb = bytes as f64 / MB;
    if mb >= 1000.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else {
        format!("{:.0} MB", mb.max(1.0))
    }
}

/// True if `a` and `b` are on the same drive / file system (unknown counts as different).
fn same_volume(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::metadata(a), std::fs::metadata(b)) {
            (Ok(x), Ok(y)) => x.dev() == y.dev(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        use std::path::Component;
        let root = |p: &Path| match p.components().next() {
            Some(Component::Prefix(x)) => Some(x.as_os_str().to_ascii_lowercase()),
            _ => None,
        };
        root(a).is_some() && root(a) == root(b)
    }
}

/// Fail early, before the first ffmpeg pass, if the drive of the work folder or of the output
/// folder has less free space than `need` (when both are on one drive, the sum). `free`
/// returns a folder's free bytes, or `None` if unknown (then that drive is not checked).
pub fn check_space(
    need: DiskUse,
    work_dir: &Path,
    out_dir: &Path,
    free: &dyn Fn(&Path) -> Option<u64>,
) -> Result<(), String> {
    if same_volume(work_dir, out_dir) {
        let total = need.work.saturating_add(need.output);
        if let Some(f) = free(out_dir) {
            if f < total {
                let detail = if need.work > 0 {
                    format!(
                        " ({} for temporary files, {} for the output)",
                        human(need.work),
                        human(need.output)
                    )
                } else {
                    String::new()
                };
                return Err(format!(
                    "{DISK_FULL_PREFIX} on the drive with the temporary folder and the output \
                     folder ({}): about {} is needed{detail}, but only {} is free. Free up \
                     space or choose an output folder on another drive.",
                    out_dir.display(),
                    human(total),
                    human(f)
                ));
            }
        }
        return Ok(());
    }
    if need.work > 0 {
        if let Some(f) = free(work_dir) {
            if f < need.work {
                return Err(format!(
                    "{DISK_FULL_PREFIX} for the temporary files: about {} is needed on the \
                     drive with the temporary folder ({}), but only {} is free. Free up space \
                     on that drive.",
                    human(need.work),
                    work_dir.parent().unwrap_or(work_dir).display(),
                    human(f)
                ));
            }
        }
    }
    if let Some(f) = free(out_dir) {
        if f < need.output {
            return Err(format!(
                "{DISK_FULL_PREFIX} in the output folder ({}): about {} is needed, but only {} \
                 is free on its drive. Free up space or choose an output folder on another \
                 drive.",
                out_dir.display(),
                human(need.output),
                human(f)
            ));
        }
    }
    Ok(())
}

/// Free bytes on the drive of `p`, if the OS tells.
pub fn free_space(p: &Path) -> Option<u64> {
    fs4::available_space(p).ok()
}

/// `name` is `prefix` followed by exactly `n` ASCII letters/digits (tempfile's random part)
/// and then `suffix`.
fn is_ours(name: &str, prefix: &str, n: usize, suffix: &str) -> bool {
    name.strip_prefix(prefix)
        .and_then(|r| r.strip_suffix(suffix))
        .is_some_and(|r| r.len() == n && r.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Newest modification time of `p` and, for a folder, its direct entries (not following
/// links), so a folder a running job is still writing into does not look old.
fn newest_mtime(p: &Path, meta: &std::fs::Metadata) -> Option<SystemTime> {
    let mut t = meta.modified().ok()?;
    if meta.is_dir() {
        for e in std::fs::read_dir(p).ok()?.flatten() {
            if let Ok(m) = e.path().symlink_metadata().and_then(|m| m.modified()) {
                t = t.max(m);
            }
        }
    }
    Some(t)
}

/// On unix, only entries owned by this process's user are ever removed, so running as root
/// or with a shared temp folder never deletes another user's look-alike folders.
#[cfg(unix)]
fn owned_by_us(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions and cannot fail.
    meta.uid() == unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn owned_by_us(_meta: &std::fs::Metadata) -> bool {
    true
}

/// What a leftover entry is, if it is one of ours.
#[derive(PartialEq)]
enum Kind {
    Dir,
    File,
}

/// Remove `p` if it is a real (non-link) entry of the expected kind, last changed more than
/// `older_than` ago. Never follows a symbolic link: a link is skipped.
fn remove_if_stale(p: &Path, kind: Kind, older_than: Duration, now: SystemTime) -> bool {
    let Ok(meta) = p.symlink_metadata() else {
        return false;
    };
    let ft = meta.file_type();
    let right_kind = match kind {
        Kind::Dir => ft.is_dir(),
        Kind::File => ft.is_file(),
    };
    if ft.is_symlink() || !right_kind || !owned_by_us(&meta) {
        return false;
    }
    let old = newest_mtime(p, &meta)
        .and_then(|t| now.duration_since(t).ok())
        .is_some_and(|age| age > older_than);
    if !old {
        return false;
    }
    // remove_dir_all does not follow links inside the folder (or a link swapped in for it).
    match kind {
        Kind::Dir => std::fs::remove_dir_all(p).is_ok(),
        Kind::File => std::fs::remove_file(p).is_ok(),
    }
}

/// Remove ClipCutter's own leftovers from jobs that never cleaned up (the app was killed or
/// crashed): `clipcutter-<random>` work folders directly in `temp_root` (and cc-download's
/// `clipcutter-ytdlp-<random>` temp folders and `clipcutter-info-<random>` saved look-ups,
/// the latter (and `clipcutter-preview-<random>` preview folders) already after [`cc_download::INFO_MAX_AGE`] if that is shorter, since they are
/// of no use after it), and in each of
/// `output_dirs` the hidden `.ClipCutter-<random>` part folders, legacy
/// `.ClipCutter-<random>.part.mp4` files and `.ClipCutter-write-test-<random>` files. Only
/// entries whose name matches exactly, that are real folders/files (symbolic links are never
/// followed or removed), and that nothing changed for longer than `older_than`. Nothing else
/// is touched; errors are ignored. Returns what was removed.
pub fn sweep_stale(
    temp_root: &Path,
    output_dirs: &[PathBuf],
    older_than: Duration,
) -> Vec<PathBuf> {
    let now = SystemTime::now();
    let mut removed = Vec::new();
    let mut sweep = |dir: &Path, pick: &dyn Fn(&str) -> Option<(Kind, Duration)>| {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let name = e.file_name();
            let Some((kind, older_than)) = name.to_str().and_then(pick) else {
                continue;
            };
            let p = e.path();
            if remove_if_stale(&p, kind, older_than, now) {
                removed.push(p);
            }
        }
    };
    sweep(temp_root, &|n| {
        // Job work folders, and cc-download's private yt-dlp temp folders (info/version runs).
        if is_ours(n, "clipcutter-", 12, "") || is_ours(n, "clipcutter-ytdlp-", 12, "") {
            Some((Kind::Dir, older_than))
        } else if is_ours(n, cc_download::INFO_DIR_PREFIX, 12, "")
            || is_ours(n, cc_download::PREVIEW_DIR_PREFIX, 12, "")
        {
            // Saved look-ups (stream links, title) and preview copies for the "Pick on
            // video" tab: useless to a new run once older than INFO_MAX_AGE.
            Some((Kind::Dir, older_than.min(cc_download::INFO_MAX_AGE)))
        } else {
            None
        }
    });
    for d in output_dirs {
        sweep(d, &|n| {
            if is_ours(n, ".ClipCutter-", 12, "") {
                Some((Kind::Dir, older_than))
            } else if is_ours(n, ".ClipCutter-", 12, ".part.mp4")
                || is_ours(n, ".ClipCutter-write-test-", 8, "")
            {
                Some((Kind::File, older_than))
            } else {
                None
            }
        });
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1024 * 1024;

    #[test]
    fn space_check_names_the_short_drive() {
        let t = tempfile::tempdir().unwrap();
        let (work, out) = (t.path().join("clipcutter-x"), t.path().join("out"));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        let need = DiskUse {
            work: 700 * MB,
            output: 400 * MB,
        };
        // Same drive: the sum is needed.
        check_space(need, &work, &out, &|_| Some(2000 * MB)).unwrap();
        let e = check_space(need, &work, &out, &|_| Some(900 * MB)).unwrap_err();
        assert!(e.starts_with(DISK_FULL_PREFIX), "{e}");
        assert!(e.contains("about 1.1 GB is needed"), "{e}");
        assert!(
            e.contains("700 MB for temporary files, 400 MB for the output"),
            "{e}"
        );
        assert!(e.contains("only 900 MB is free"), "{e}");
        // Unknown free space: no check.
        check_space(need, &work, &out, &|_| None).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn space_check_separate_drives() {
        // /dev/shm (tmpfs) and a normal temp dir are different file systems on Linux.
        let shm = Path::new("/dev/shm");
        let t = tempfile::tempdir().unwrap();
        if !shm.is_dir() || same_volume(shm, t.path()) {
            return;
        }
        let need = DiskUse {
            work: 700 * MB,
            output: 400 * MB,
        };
        let work = shm.join("clipcutter-x");
        let out = t.path();
        let free = |want: &'static str, n: u64| {
            move |p: &Path| Some(if p.starts_with(want) { n } else { 100_000 * MB })
        };
        let e = check_space(need, &work, out, &free("/dev/shm", 500 * MB)).unwrap_err();
        assert!(e.contains("for the temporary files"), "{e}");
        assert!(e.contains("(/dev/shm)"), "{e}");
        let tp: &'static str = Box::leak(out.to_string_lossy().into_owned().into_boxed_str());
        let e = check_space(need, &work, out, &free(tp, 300 * MB)).unwrap_err();
        assert!(e.contains("in the output folder"), "{e}");
        assert!(e.contains("about 400 MB is needed"), "{e}");
        check_space(need, &work, out, &free(tp, 450 * MB)).unwrap();
    }

    #[test]
    fn free_space_of_temp_dir_is_known() {
        assert!(free_space(&std::env::temp_dir()).is_some_and(|f| f > 0));
    }

    #[cfg(unix)]
    fn age(p: &Path, secs: u64) {
        let t = SystemTime::now() - Duration::from_secs(secs);
        let f = std::fs::File::options()
            .read(true)
            .open(p)
            .or_else(|_| std::fs::File::open(p))
            .unwrap();
        f.set_modified(t).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn sweep_removes_only_our_stale_leftovers() {
        use std::os::unix::fs::symlink;
        let t = tempfile::tempdir().unwrap();
        let temp = t.path().join("tmp");
        let out = t.path().join("out");
        let victim = t.path().join("victim");
        for d in [&temp, &out, &victim] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(victim.join("precious.txt"), b"keep").unwrap();
        let hour = 3600;
        // Stale and ours.
        let work = temp.join("clipcutter-AbC123xyz789");
        std::fs::create_dir(&work).unwrap();
        std::fs::write(work.join("AAAAAAAAAAA.mp4"), b"v").unwrap();
        std::fs::create_dir(work.join("clipcutter-edit-0123456789abcdef")).unwrap();
        age(&work.join("AAAAAAAAAAA.mp4"), 48 * hour);
        age(&work.join("clipcutter-edit-0123456789abcdef"), 48 * hour);
        age(&work, 48 * hour);
        let part_dir = out.join(".ClipCutter-AbC123xyz789");
        std::fs::create_dir(&part_dir).unwrap();
        std::fs::write(part_dir.join("part.mp4"), b"p").unwrap();
        age(&part_dir.join("part.mp4"), 48 * hour);
        age(&part_dir, 48 * hour);
        let legacy = out.join(".ClipCutter-AbC123xyz789.part.mp4");
        std::fs::write(&legacy, b"p").unwrap();
        age(&legacy, 48 * hour);
        let ytdlp_tmp = temp.join("clipcutter-ytdlp-Q1w2E3r4T5y6");
        std::fs::create_dir(&ytdlp_tmp).unwrap();
        age(&ytdlp_tmp, 48 * hour);
        // A saved look-up from a crashed run: an hour old is enough (INFO_MAX_AGE is 30 min).
        let info = temp.join("clipcutter-info-Z9y8X7w6V5u4");
        std::fs::create_dir(&info).unwrap();
        std::fs::write(info.join("AAAAAAAAAAA.json"), b"{}").unwrap();
        age(&info.join("AAAAAAAAAAA.json"), hour);
        age(&info, hour);
        // A preview folder from a crashed run, likewise.
        let preview = temp.join("clipcutter-preview-P1r2E3v4I5e6");
        std::fs::create_dir(&preview).unwrap();
        std::fs::write(preview.join("AAAAAAAAAAA.mp4"), b"v").unwrap();
        age(&preview.join("AAAAAAAAAAA.mp4"), hour);
        age(&preview, hour);
        // Saved look-ups still in use (another running copy of the app) stay.
        let info_fresh = temp.join("clipcutter-info-Fresh1Fresh1");
        std::fs::create_dir(&info_fresh).unwrap();
        age(&info_fresh, 10 * 60);
        let wt = out.join(".ClipCutter-write-test-abcd1234");
        std::fs::write(&wt, b"w").unwrap();
        age(&wt, 48 * hour);
        // Ours but recent (a running job), or a recent file inside an old folder.
        let fresh = temp.join("clipcutter-fresh0fresh0");
        std::fs::create_dir(&fresh).unwrap();
        let busy = out.join(".ClipCutter-busy00busy00");
        std::fs::create_dir(&busy).unwrap();
        std::fs::write(busy.join("part.mp4"), b"p").unwrap();
        age(&busy, 48 * hour);
        // Not ours: similar names, the user's files, and links (even to old folders).
        let others = [
            temp.join("clipcutter-settings"),
            temp.join("clipcutter-AbC123xyz789x"),
            temp.join("clipcutter-info-short"),
            temp.join("clipcutter-preview-short"),
            temp.join("clipcutter-info-Z9y8X7w6V5u4.json"),
            temp.join("clipcutter-info-Z9y8X7w6V5u4x"),
            out.join(".ClipCutter-notes.txt"),
            out.join("My video.mp4"),
            // Lower-case look-alike with its own id: macOS and Windows file names ignore
            // case, so reusing an id from above would name the same entry.
            out.join(".clipcutter-ZyX987wvu654"),
            // Wrong length or characters (each with its own id, for the same reason).
            out.join(".ClipCutter-Short1short"),
            out.join(".ClipCutter-Dash1-dash1-"),
            out.join(".ClipCutter-write-test-sev7en7"),
            out.join(".ClipCutter-Tail1tail1ta.part.mp4.bak"),
        ];
        for o in &others {
            std::fs::write(o, b"user").unwrap();
            age(o, 48 * hour);
        }
        let link_dir = temp.join("clipcutter-LinkLinkLink");
        symlink(&victim, &link_dir).unwrap();
        let link_part = out.join(".ClipCutter-LinkLinkLink");
        symlink(&victim, &link_part).unwrap();
        let link_file = out.join(".ClipCutter-LinkLinkLink.part.mp4");
        symlink(victim.join("precious.txt"), &link_file).unwrap();
        age(&victim, 48 * hour);

        let mut removed = sweep_stale(
            &temp,
            std::slice::from_ref(&out),
            Duration::from_secs(24 * hour),
        );
        removed.sort();
        let mut want = vec![
            work.clone(),
            ytdlp_tmp.clone(),
            info.clone(),
            preview.clone(),
            part_dir.clone(),
            legacy.clone(),
            wt.clone(),
        ];
        want.sort();
        assert_eq!(removed, want);
        for p in &want {
            assert!(p.symlink_metadata().is_err(), "{p:?} not removed");
        }
        for p in others.iter().chain([
            &fresh,
            &busy,
            &info_fresh,
            &link_dir,
            &link_part,
            &link_file,
        ]) {
            assert!(p.symlink_metadata().is_ok(), "{p:?} removed");
        }
        assert_eq!(std::fs::read(victim.join("precious.txt")).unwrap(), b"keep");
        // Missing folders are fine.
        assert!(sweep_stale(
            &t.path().join("nope"),
            &[t.path().join("nope2")],
            Duration::ZERO
        )
        .is_empty());
    }
}
