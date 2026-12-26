//! The updatable yt-dlp: whole unpacked ("onedir") builds in version folders under
//! `<app data>/yt-dlp/`, and a record file that says which one is active.
//!
//! ```text
//! <app data>/yt-dlp/active.json        the record (replaced atomically: temp file + rename)
//! <app data>/yt-dlp/2026.12.12/        a full build: launcher + _internal/
//! <app data>/yt-dlp/2027.01.05/        a newer one from "Update yt-dlp"
//! <app data>/yt-dlp/.lock              held while folders or the record change
//! <app data>/yt-dlp/.tmp-*, .dl-*      leftovers of an interrupted copy or download
//! ```
//!
//! A folder is never changed once the record names it: an update unpacks a new folder,
//! checks it runs, then switches the record. Old folders are deleted only at a later
//! [`ensure_updatable_copy`] (app start), never one a yt-dlp of this process is running
//! from, and the previous one stays until the new one has run once. A folder Windows
//! still has locked is simply left for the next start.
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{looks_like_version, process, version_key, DlError};

/// Name of the bundled folder in the app's resources directory.
pub const BUNDLE_DIR: &str = "yt-dlp-onedir";
/// Written into the bundled folder by scripts/fetch-sidecars.mjs.
pub const BUNDLE_MANIFEST: &str = "clipcutter-bundle.json";
/// `<app data>/yt-dlp`.
pub const STORE_DIR: &str = "yt-dlp";
pub const RECORD_FILE: &str = "active.json";
const LOCK_FILE: &str = ".lock";
pub(crate) const TMP_PREFIX: &str = ".tmp-";
pub(crate) const DOWNLOAD_PREFIX: &str = ".dl-";
/// The record's temp file while it is replaced.
const RECORD_TMP_PREFIX: &str = ".active.";

/// How long the first run of a version folder may take: macOS and Windows Defender
/// scan the ~150 new files once (15 s on an Intel Mac), later runs take about 0.5 s.
pub const FIRST_RUN_TIMEOUT: Duration = Duration::from_secs(60);

/// The executable at the top of the onedir build for this platform.
pub fn launcher_name() -> &'static str {
    if cfg!(windows) {
        "yt-dlp.exe"
    } else if cfg!(target_os = "macos") {
        "yt-dlp_macos"
    } else {
        "yt-dlp_linux"
    }
}

/// The yt-dlp release asset with this platform's onedir build.
pub fn release_asset() -> &'static str {
    if cfg!(windows) {
        "yt-dlp_win.zip"
    } else if cfg!(target_os = "macos") {
        "yt-dlp_macos.zip"
    } else {
        "yt-dlp_linux.zip"
    }
}

/// `<resources>/yt-dlp-onedir`.
pub fn bundled_dir(resource_dir: &Path) -> PathBuf {
    resource_dir.join(BUNDLE_DIR)
}

/// `<bundle>/<launcher>`.
pub fn launcher_in(dir: &Path) -> PathBuf {
    dir.join(launcher_name())
}

/// `<app data>/yt-dlp`.
pub fn store_root(data_dir: &Path) -> PathBuf {
    data_dir.join(STORE_DIR)
}

/// Where a version folder came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    /// Copied from the build bundled with the app.
    Bundle,
    /// Downloaded by "Update yt-dlp".
    Update,
}

impl Origin {
    pub fn describe(self) -> &'static str {
        match self {
            Origin::Bundle => "the app bundle",
            Origin::Update => "an update",
        }
    }
}

/// One version folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Slot {
    /// Folder name under the store root.
    pub folder: String,
    /// What the build says with `--version` (empty until known).
    pub version: String,
    pub origin: Origin,
    /// For [`Origin::Bundle`]: which bundled build was copied (the zip's SHA-256 from the
    /// bundle manifest, or the launcher's size and time without one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
}

/// `active.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub schema: u32,
    pub active: Slot,
    /// The folder that was active before; kept until `active` has run once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<Slot>,
    /// `active` has answered `--version` since the switch.
    #[serde(default)]
    pub confirmed: bool,
}

/// A folder name the record may use: one plain path part, not hidden.
fn safe_folder(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

impl Record {
    pub fn read(root: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(root.join(RECORD_FILE)).ok()?;
        let r: Record = serde_json::from_str(&text).ok()?;
        let ok = r.schema == 1
            && safe_folder(&r.active.folder)
            && r.previous.as_ref().is_none_or(|p| safe_folder(&p.folder));
        ok.then_some(r)
    }

    /// Replace the record atomically: a temp file next to it, then rename.
    pub fn write(&self, root: &Path) -> Result<(), DlError> {
        use std::io::Write;
        let io = |e: std::io::Error| DlError::Io(format!("save the yt-dlp record: {e}"));
        let mut tmp = tempfile::Builder::new()
            .prefix(RECORD_TMP_PREFIX)
            .suffix(".tmp")
            .tempfile_in(root)
            .map_err(io)?;
        let text = serde_json::to_string_pretty(self).expect("record serializes");
        tmp.write_all(text.as_bytes()).map_err(io)?;
        tmp.as_file().sync_all().map_err(io)?;
        tmp.persist(root.join(RECORD_FILE))
            .map_err(|e| io(e.error))?;
        Ok(())
    }

    pub fn launcher(&self, root: &Path) -> PathBuf {
        launcher_in(&root.join(&self.active.folder))
    }
}

/// What the app runs, for the diagnostics report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveYtdlp {
    pub dir: PathBuf,
    pub launcher: PathBuf,
    pub version: String,
    pub origin: Origin,
    pub confirmed: bool,
    pub previous: Option<String>,
}

/// The active version folder in `<data_dir>/yt-dlp`, from the record (nothing is run).
pub fn active_ytdlp(data_dir: &Path) -> Option<ActiveYtdlp> {
    let root = store_root(data_dir);
    let r = Record::read(&root)?;
    let dir = root.join(&r.active.folder);
    Some(ActiveYtdlp {
        launcher: launcher_in(&dir),
        dir,
        version: r.active.version,
        origin: r.active.origin,
        confirmed: r.confirmed,
        previous: r.previous.map(|p| p.folder),
    })
}

/// The bundled build: its version (from the manifest) and an id that changes with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Bundle {
    pub version: Option<String>,
    pub id: String,
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    sha256: String,
}

pub(crate) fn read_bundle(dir: &Path) -> Result<Bundle, DlError> {
    let launcher = launcher_in(dir);
    if !launcher.is_file() {
        return Err(DlError::Io(format!(
            "the bundled yt-dlp is missing: {}",
            launcher.display()
        )));
    }
    if let Some(m) = std::fs::read_to_string(dir.join(BUNDLE_MANIFEST))
        .ok()
        .and_then(|t| serde_json::from_str::<Manifest>(&t).ok())
        .filter(|m| looks_like_version(&m.version))
    {
        return Ok(Bundle {
            version: Some(m.version),
            id: format!("sha256:{}", m.sha256),
        });
    }
    // No manifest (a hand-made dev folder): the launcher's size and time identify it.
    let s = crate::FileStamp::of(&launcher)
        .ok_or_else(|| DlError::Io("cannot read the bundled yt-dlp".into()))?;
    Ok(Bundle {
        version: None,
        id: format!("stamp:{}:{}", s.len, s.modified_nanos),
    })
}

/// Held while folders or the record change (also across app instances).
pub(crate) struct StoreLock(#[allow(dead_code)] std::fs::File);

pub(crate) fn lock_store(root: &Path) -> Result<StoreLock, DlError> {
    let io = |e: std::io::Error| DlError::Io(format!("{}: {e}", root.display()));
    std::fs::create_dir_all(root).map_err(io)?;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join(LOCK_FILE))
        .map_err(io)?;
    f.lock().map_err(io)?;
    Ok(StoreLock(f))
}

/// A free folder name for `version` (`2026.12.12`, `2026.12.12-2`, ...).
pub(crate) fn free_name(root: &Path, version: &str) -> String {
    let base = if safe_folder(version) && looks_like_version(version) {
        version.to_string()
    } else {
        "build".to_string()
    };
    (1..)
        .map(|i| {
            if i == 1 {
                base.clone()
            } else {
                format!("{base}-{i}")
            }
        })
        .find(|n| !root.join(n).exists())
        .expect("some name is free")
}

/// Copy a folder tree (files keep their permissions; symlinks are copied as links).
pub(crate) fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let t = e.file_type()?;
        let dest = to.join(e.file_name());
        if t.is_dir() {
            copy_tree(&e.path(), &dest)?;
        } else if t.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(std::fs::read_link(e.path())?, &dest)?;
            #[cfg(not(unix))]
            std::fs::copy(e.path(), &dest).map(|_| ())?;
        } else {
            std::fs::copy(e.path(), &dest)?;
        }
    }
    Ok(())
}

/// Copy the bundled folder to a new version folder (via a temp folder, so a half copy is
/// never named) and make it active, keeping the old active one as `previous`.
fn install_bundle(root: &Path, bundle_dir: &Path, bundle: &Bundle) -> Result<Record, DlError> {
    let io = |e: std::io::Error| DlError::Io(format!("copy yt-dlp: {e}"));
    let tmp = tempfile::Builder::new()
        .prefix(TMP_PREFIX)
        .tempdir_in(root)
        .map_err(io)?;
    copy_tree(bundle_dir, tmp.path()).map_err(io)?;
    let version = bundle.version.clone().unwrap_or_default();
    let name = free_name(root, &version);
    let tmp = tmp.keep();
    if let Err(e) = std::fs::rename(&tmp, root.join(&name)) {
        let _ = crate::remove_dir_all_retry(&tmp);
        return Err(io(e));
    }
    let old = Record::read(root);
    let previous = old
        .map(|r| r.active)
        .filter(|s| launcher_in(&root.join(&s.folder)).is_file());
    let rec = Record {
        schema: 1,
        active: Slot {
            folder: name,
            version,
            origin: Origin::Bundle,
            bundle_id: Some(bundle.id.clone()),
        },
        previous,
        confirmed: false,
    };
    rec.write(root)?;
    Ok(rec)
}

/// Whether the bundled build must replace the active folder.
pub(crate) fn needs_bundle(root: &Path, rec: Option<&Record>, bundle: &Bundle) -> bool {
    let Some(r) = rec else { return true };
    if !r.launcher(root).is_file() {
        return true;
    }
    match r.active.origin {
        // An app update with another bundled build (newer or not): it replaces a copy that
        // was never updated, as the single-file copy did.
        Origin::Bundle => r.active.bundle_id.as_deref() != Some(bundle.id.as_str()),
        // An updated copy stays unless the app now bundles a newer yt-dlp.
        Origin::Update => bundle.version.as_deref().is_some_and(|b| {
            !looks_like_version(&r.active.version)
                || version_key(b) > version_key(&r.active.version)
        }),
    }
}

/// Delete everything in the store root except the record, the lock, the active folder and
/// (until the active one has run) the previous one. Folders a yt-dlp of this process runs
/// from are skipped; what cannot be deleted (Windows locks) is left for the next start.
pub(crate) fn cleanup(root: &Path, rec: &Record) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let keep = name == RECORD_FILE
            || name == LOCK_FILE
            || name == rec.active.folder
            || (!rec.confirmed && rec.previous.as_ref().is_some_and(|p| p.folder == name));
        // Another app instance may be copying, downloading or saving the record into a fresh
        // temp entry. Older ones are what a crash or force-quit during an update or a copy
        // left behind (the updater's only temp files: everything it writes is in this root).
        let fresh_tmp = (name.starts_with(TMP_PREFIX)
            || name.starts_with(DOWNLOAD_PREFIX)
            || name.starts_with(RECORD_TMP_PREFIX))
            && e.metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age < Duration::from_secs(3600));
        if keep || fresh_tmp {
            continue;
        }
        let p = e.path();
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            process::unless_in_use(&p, || {
                let _ = crate::remove_dir_all_retry(&p);
            });
        } else {
            let _ = crate::remove_file_retry(&p);
        }
    }
}

/// The single-file copy of earlier builds: `<app data>/bin/yt-dlp[.exe]` and its stamp,
/// record and temp files. Removed at the first start; the folder too if nothing else is in it.
pub(crate) fn remove_legacy_copy(data_dir: &Path) {
    let bin = data_dir.join("bin");
    let Ok(entries) = std::fs::read_dir(&bin) else {
        return;
    };
    let exe = format!("yt-dlp{}", std::env::consts::EXE_SUFFIX);
    for e in entries.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        let ours = n == exe
            || n == ".bundled-yt-dlp-version"
            || n == ".copied-from"
            || n == format!("{exe}.version")
            || (n.starts_with(&format!(".{exe}.")) && n.ends_with(".tmp"));
        if ours {
            let _ = crate::remove_file_retry(&e.path());
        }
    }
    let _ = std::fs::remove_dir(&bin);
}

/// Run the launcher's `--version` (remembered per file) with the first-run allowance.
fn runs(launcher: &Path) -> Result<String, DlError> {
    crate::ytdlp_version_within(launcher, FIRST_RUN_TIMEOUT)
}

/// Make sure a runnable yt-dlp version folder is active in `<data_dir>/yt-dlp/` and return
/// its launcher. `bundle_dir` is the bundled onedir folder (`<resources>/yt-dlp-onedir`).
///
/// First start, or an app update that bundles another build: the bundled folder is copied
/// into a new version folder and the record switched to it. An updated folder stays while
/// it is at least as new as the bundled build. The active folder is run once
/// (`--version`); if it fails, the previous folder or a fresh copy of the bundle is used.
/// Folders no longer needed are deleted afterwards (see [`cleanup`]); the single-file copy
/// of earlier builds is removed.
pub fn ensure_updatable_copy(bundle_dir: &Path, data_dir: &Path) -> Result<PathBuf, DlError> {
    remove_legacy_copy(data_dir);
    let root = store_root(data_dir);
    let _lock = lock_store(&root)?;
    let bundle = read_bundle(bundle_dir)?;
    let mut rec = Record::read(&root);
    let mut fresh = false;
    if needs_bundle(&root, rec.as_ref(), &bundle) {
        rec = Some(install_bundle(&root, bundle_dir, &bundle)?);
        fresh = true;
    }
    let mut rec = rec.expect("a record");
    loop {
        match runs(&rec.launcher(&root)) {
            Ok(v) => {
                if !rec.confirmed || rec.active.version != v {
                    rec.active.version = v;
                    rec.confirmed = true;
                    rec.previous = None;
                    rec.write(&root)?;
                }
                cleanup(&root, &rec);
                return Ok(rec.launcher(&root));
            }
            Err(e) => {
                // The newest good one: the previous folder if it still runs ...
                if let Some(prev) = rec.previous.clone() {
                    if runs(&launcher_in(&root.join(&prev.folder))).is_ok() {
                        rec = Record {
                            schema: 1,
                            active: prev,
                            previous: None,
                            confirmed: false,
                        };
                        rec.write(&root)?;
                        continue;
                    }
                }
                // ... else a fresh copy of the bundle, once.
                if fresh {
                    // Nothing runs from the app data folder (e.g. a policy that blocks
                    // programs there): keep only the newest copy, so a failed start does
                    // not leave another full copy behind every time.
                    if rec.previous.take().is_some() {
                        let _ = rec.write(&root);
                    }
                    cleanup(&root, &rec);
                    return Err(e);
                }
                rec = install_bundle(&root, bundle_dir, &bundle)?;
                fresh = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(folder: &str, version: &str, origin: Origin) -> Slot {
        Slot {
            folder: folder.into(),
            version: version.into(),
            origin,
            bundle_id: (origin == Origin::Bundle).then(|| "sha256:aa".into()),
        }
    }

    #[test]
    fn record_round_trip_and_unsafe_folders() {
        let d = tempfile::tempdir().unwrap();
        let r = Record {
            schema: 1,
            active: slot("2026.12.12", "2026.12.12", Origin::Update),
            previous: Some(slot("2026.11.01", "2026.11.01", Origin::Bundle)),
            confirmed: false,
        };
        r.write(d.path()).unwrap();
        assert_eq!(Record::read(d.path()).unwrap(), r);
        let text = std::fs::read_to_string(d.path().join(RECORD_FILE)).unwrap();
        assert!(text.contains("\"origin\": \"update\""), "{text}");
        // No temp files are left.
        let names: Vec<_> = std::fs::read_dir(d.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [RECORD_FILE]);
        for bad in ["..", "../x", "a/b", ".tmp-1", "", "C:", "a\\b"] {
            let mut r2 = r.clone();
            r2.active.folder = bad.into();
            std::fs::write(
                d.path().join(RECORD_FILE),
                serde_json::to_string(&r2).unwrap(),
            )
            .unwrap();
            assert_eq!(Record::read(d.path()), None, "{bad:?}");
        }
        std::fs::write(d.path().join(RECORD_FILE), "garbage").unwrap();
        assert_eq!(Record::read(d.path()), None);
    }

    #[test]
    fn bundle_replaces_only_what_it_should() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let b = Bundle {
            version: Some("2026.12.12".into()),
            id: "sha256:aa".into(),
        };
        assert!(needs_bundle(root, None, &b));
        let mut r = Record {
            schema: 1,
            active: slot("2026.12.12", "2026.12.12", Origin::Bundle),
            previous: None,
            confirmed: true,
        };
        // Folder missing.
        assert!(needs_bundle(root, Some(&r), &b));
        std::fs::create_dir_all(root.join("2026.12.12")).unwrap();
        std::fs::write(launcher_in(&root.join("2026.12.12")), "x").unwrap();
        assert!(!needs_bundle(root, Some(&r), &b));
        // Another bundled build (an app update), even of the same version.
        let other = Bundle {
            id: "sha256:bb".into(),
            ..b.clone()
        };
        assert!(needs_bundle(root, Some(&r), &other));
        // Updated copies stay unless the bundle is newer.
        r.active.origin = Origin::Update;
        assert!(!needs_bundle(root, Some(&r), &other));
        let newer = Bundle {
            version: Some("2027.01.01".into()),
            id: "sha256:cc".into(),
        };
        assert!(needs_bundle(root, Some(&r), &newer));
        let unknown = Bundle {
            version: None,
            id: "stamp:1:2".into(),
        };
        assert!(!needs_bundle(root, Some(&r), &unknown));
    }

    #[test]
    fn cleanup_keeps_active_previous_until_confirmed() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        for f in ["a", "b", "c", "x-unknown", "stray.txt"] {
            if f.ends_with(".txt") {
                std::fs::write(root.join(f), "z").unwrap();
            } else {
                std::fs::create_dir_all(root.join(f).join("_internal")).unwrap();
            }
        }
        std::fs::write(root.join(LOCK_FILE), "").unwrap();
        let mut r = Record {
            schema: 1,
            active: slot("a", "2026.12.12", Origin::Update),
            previous: Some(slot("b", "2026.11.01", Origin::Bundle)),
            confirmed: false,
        };
        r.write(root).unwrap();
        cleanup(root, &r);
        let mut names: Vec<String> = std::fs::read_dir(root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, [LOCK_FILE, "a", RECORD_FILE, "b"]);
        r.confirmed = true;
        cleanup(root, &r);
        assert!(!root.join("b").exists());
        assert!(root.join("a").exists());
    }

    /// What a crash during an update or a copy leaves: removed once older than an hour (a
    /// younger one may belong to another running ClipCutter window).
    #[test]
    fn cleanup_removes_stale_update_leftovers() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        std::fs::create_dir_all(root.join("a").join("_internal")).unwrap();
        let r = Record {
            schema: 1,
            active: slot("a", "2026.12.12", Origin::Update),
            previous: None,
            confirmed: true,
        };
        r.write(root).unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(2 * 3600);
        let age = |p: &Path| {
            std::fs::File::open(p).unwrap().set_modified(old).unwrap();
        };
        let stale_zip = root.join(".dl-AbCdEf.zip");
        let stale_rec = root.join(".active.XyZ123.tmp");
        let stale_dir = root.join(".tmp-QwErTy");
        std::fs::write(&stale_zip, "z").unwrap();
        std::fs::write(&stale_rec, "{").unwrap();
        std::fs::create_dir_all(stale_dir.join("build")).unwrap();
        for p in [&stale_zip, &stale_rec] {
            age(p);
        }
        #[cfg(unix)]
        age(&stale_dir);
        let fresh_zip = root.join(".dl-fresh1.zip");
        let fresh_rec = root.join(".active.fresh1.tmp");
        std::fs::write(&fresh_zip, "z").unwrap();
        std::fs::write(&fresh_rec, "{").unwrap();
        cleanup(root, &r);
        assert!(!stale_zip.exists() && !stale_rec.exists());
        #[cfg(unix)]
        assert!(!stale_dir.exists());
        assert!(fresh_zip.exists() && fresh_rec.exists());
        assert!(root.join("a").exists() && root.join(RECORD_FILE).exists());
    }

    #[test]
    fn a_folder_in_use_is_not_deleted() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        std::fs::create_dir_all(root.join("old")).unwrap();
        std::fs::create_dir_all(root.join("new")).unwrap();
        let r = Record {
            schema: 1,
            active: slot("new", "2026.12.12", Origin::Update),
            previous: None,
            confirmed: true,
        };
        let guard = process::InUse::new(&launcher_in(&root.join("old")));
        cleanup(root, &r);
        assert!(root.join("old").exists());
        drop(guard);
        cleanup(root, &r);
        assert!(!root.join("old").exists());
    }

    #[test]
    fn legacy_single_file_copy_is_removed() {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = format!("yt-dlp{}", std::env::consts::EXE_SUFFIX);
        for f in [
            exe.clone(),
            ".bundled-yt-dlp-version".into(),
            ".copied-from".into(),
            format!(".{exe}.abc.tmp"),
        ] {
            std::fs::write(bin.join(f), "x").unwrap();
        }
        remove_legacy_copy(d.path());
        assert!(!bin.exists());
        // Something else in bin/ is not ours: kept, with the folder.
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(&exe), "x").unwrap();
        std::fs::write(bin.join("notes.txt"), "mine").unwrap();
        remove_legacy_copy(d.path());
        assert!(!bin.join(&exe).exists());
        assert!(bin.join("notes.txt").exists());
    }

    #[test]
    fn free_names() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(free_name(d.path(), "2026.12.12"), "2026.12.12");
        std::fs::create_dir(d.path().join("2026.12.12")).unwrap();
        assert_eq!(free_name(d.path(), "2026.12.12"), "2026.12.12-2");
        assert_eq!(free_name(d.path(), "../evil"), "build");
        assert_eq!(free_name(d.path(), ""), "build");
    }
}
