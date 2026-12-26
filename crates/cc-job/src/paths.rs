//! Sidecar locations, default folders, the private work folder and the set of
//! files this process wrote.
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Tauri 2 copies each `externalBin` next to the main executable, without the
/// target-triple suffix (`ffmpeg`, `ffmpeg.exe`). `cargo build` does the same
/// for dev builds via tauri-build.
///
/// On Linux the bundled tools are named `clipcutter-ffmpeg` etc. (tauri.linux.conf.json):
/// the .deb puts them in /usr/bin, where `ffmpeg` belongs to the distribution's package.
/// That name is used when it exists, else the plain one (a hand-made folder, tests).
pub fn sidecar_path(exe_dir: &Path, name: &str) -> PathBuf {
    if cfg!(target_os = "linux") {
        let ours = exe_dir.join(format!("{LINUX_PREFIX}{name}"));
        if ours.is_file() {
            return ours;
        }
    }
    exe_dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

/// Prefix of the bundled tools' names on Linux.
pub const LINUX_PREFIX: &str = "clipcutter-";

/// Directory of the running executable.
pub fn exe_dir() -> Result<PathBuf, String> {
    let exe =
        std::env::current_exe().map_err(|e| format!("cannot find the app executable: {e}"))?;
    exe.parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "cannot find the app folder".to_string())
}

/// `<Movies or Videos>/ClipCutter`, falling back to `<home>/ClipCutter`.
pub fn default_output_dir(
    video_dir: Option<PathBuf>,
    home_dir: Option<PathBuf>,
) -> Option<PathBuf> {
    video_dir.or(home_dir).map(|d| d.join("ClipCutter"))
}

/// Create a fresh, private (0700 on unix) work folder with a random name under
/// `parent` (normally the OS temp dir). It is deleted when dropped or closed.
pub fn private_work_dir(parent: &Path) -> std::io::Result<tempfile::TempDir> {
    let mut b = tempfile::Builder::new();
    b.prefix("clipcutter-").rand_bytes(12);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        b.permissions(std::fs::Permissions::from_mode(0o700));
    }
    b.tempdir_in(parent)
}

/// Output files this process wrote; `reveal_output` only accepts these.
#[derive(Default)]
pub struct OutputRegistry {
    paths: Mutex<HashSet<PathBuf>>,
}

impl OutputRegistry {
    pub fn add(&self, p: &Path) {
        self.paths
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(p.to_path_buf());
    }

    /// Returns the registered path if `p` is exactly one of the outputs.
    pub fn lookup(&self, p: &str) -> Option<PathBuf> {
        let set = self.paths.lock().unwrap_or_else(|e| e.into_inner());
        let p = PathBuf::from(p);
        set.contains(&p).then_some(p)
    }
}

/// `ffmpeg version 7.1.1-1ubuntu1 Copyright ...` -> `7.1.1-1ubuntu1`.
pub fn parse_ffmpeg_version(stdout: &str) -> Option<String> {
    let line = stdout.lines().next()?;
    let rest = line.trim().strip_prefix("ffmpeg version ")?;
    let v = rest.split_whitespace().next()?;
    Some(v.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_tools_have_their_own_names() {
        let d = tempfile::tempdir().unwrap();
        let plain = d
            .path()
            .join(format!("ffmpeg{}", std::env::consts::EXE_SUFFIX));
        assert_eq!(sidecar_path(d.path(), "ffmpeg"), plain);
        std::fs::write(d.path().join("clipcutter-ffmpeg"), "x").unwrap();
        let want = if cfg!(target_os = "linux") {
            d.path().join("clipcutter-ffmpeg")
        } else {
            plain
        };
        assert_eq!(sidecar_path(d.path(), "ffmpeg"), want);
    }

    #[test]
    fn sidecar_is_next_to_exe() {
        let p = sidecar_path(Path::new("/opt/app"), "ffmpeg");
        assert_eq!(p.parent().unwrap(), Path::new("/opt/app"));
        assert!(p
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("ffmpeg"));
        if cfg!(windows) {
            assert!(p.to_string_lossy().ends_with(".exe"));
        } else {
            assert_eq!(p, Path::new("/opt/app/ffmpeg"));
        }
    }

    #[test]
    fn default_dir_prefers_videos() {
        assert_eq!(
            default_output_dir(Some("/u/Movies".into()), Some("/u".into())),
            Some(PathBuf::from("/u/Movies/ClipCutter"))
        );
        assert_eq!(
            default_output_dir(None, Some("/u".into())),
            Some(PathBuf::from("/u/ClipCutter"))
        );
        assert_eq!(default_output_dir(None, None), None);
    }

    #[test]
    fn work_dir_is_private_random_and_removed() {
        let parent = tempfile::tempdir().unwrap();
        let a = private_work_dir(parent.path()).unwrap();
        let b = private_work_dir(parent.path()).unwrap();
        assert_ne!(a.path(), b.path());
        let name = a.path().file_name().unwrap().to_string_lossy().to_string();
        assert!(name.starts_with("clipcutter-") && name.len() >= "clipcutter-".len() + 12);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = a.path().metadata().unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
        let pa = a.path().to_path_buf();
        std::fs::write(pa.join("x.mp4"), b"data").unwrap();
        a.close().unwrap();
        assert!(!pa.exists());
    }

    #[test]
    fn registry_only_knows_added_paths() {
        let r = OutputRegistry::default();
        r.add(Path::new("/out/a.mp4"));
        assert_eq!(r.lookup("/out/a.mp4"), Some(PathBuf::from("/out/a.mp4")));
        assert_eq!(r.lookup("/out/b.mp4"), None);
        assert_eq!(r.lookup("/out/../out/a.mp4"), None);
        assert_eq!(r.lookup("/etc/passwd"), None);
    }

    #[test]
    fn ffmpeg_version_line() {
        assert_eq!(
            parse_ffmpeg_version("ffmpeg version 7.1.1 Copyright (c) 2000-2025\nbuilt with gcc"),
            Some("7.1.1".into())
        );
        assert_eq!(
            parse_ffmpeg_version("ffmpeg version n7.0-static https://johnvansickle.com"),
            Some("n7.0-static".into())
        );
        assert_eq!(parse_ffmpeg_version("garbage"), None);
        assert_eq!(parse_ffmpeg_version(""), None);
    }
}
