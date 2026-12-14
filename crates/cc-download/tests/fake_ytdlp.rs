//! Integration tests against a fake yt-dlp (tests/fixtures/fake-yt-dlp.sh).
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cc_download::*;

const ID: &str = "dQw4w9WgXcQ";

struct Fake {
    dir: tempfile::TempDir,
    exe: PathBuf,
}

impl Fake {
    fn new(mode: &str) -> Fake {
        Self::with_version(mode, "2026.01.01")
    }

    fn with_version(mode: &str, version: &str) -> Fake {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("yt-dlp");
        let body = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-yt-dlp.sh"),
        )
        .unwrap();
        let d = dir.path().display();
        let script = format!(
            "#!/bin/sh\nFAKE_MODE='{mode}'\nFAKE_LOG='{d}/argv.txt'\nFAKE_VERSION='{version}'\n\
             FAKE_NEW_VERSION='2026.12.12'\nFAKE_OUTSIDE='{d}/outside.mp4'\nFAKE_PIDFILE='{d}/pid'\n{body}"
        );
        std::fs::write(&exe, script).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        Fake { dir, exe }
    }

    fn argv(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("argv.txt"))
            .unwrap()
            .lines()
            .map(String::from)
            .collect()
    }

    /// TMPDIR, TMP and TEMP as the fake saw them (must all be equal).
    fn temp_env(&self) -> PathBuf {
        let env = std::fs::read_to_string(self.dir.path().join("argv.txt.env")).unwrap();
        let vals: Vec<&str> = env.lines().map(|l| l.split_once('=').unwrap().1).collect();
        assert_eq!(vals.len(), 3, "{env}");
        assert!(vals.iter().all(|v| *v == vals[0]), "{env}");
        assert!(!vals[0].is_empty(), "{env}");
        PathBuf::from(vals[0])
    }

    fn grandchild_pid(&self) -> Option<i32> {
        std::fs::read_to_string(self.dir.path().join("pid"))
            .ok()?
            .trim()
            .parse()
            .ok()
    }
}

fn url() -> VideoUrl {
    validate_url(&format!("https://youtu.be/{ID}?list=PL123&t=3")).unwrap()
}

fn never() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

/// Running (not a zombie) according to /proc; on systems without /proc, `kill -0`.
fn alive(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(s) => s
            .rsplit_once(')')
            .map(|(_, r)| r.trim_start())
            .is_some_and(|r| !r.starts_with('Z')),
        Err(_) if Path::new("/proc/self").exists() => false,
        Err(_) => unsafe { libc_kill0(pid) },
    }
}

unsafe fn libc_kill0(pid: i32) -> bool {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    kill(pid, 0) == 0
}

fn assert_common(args: &[String]) {
    assert!(!args.iter().any(|a| a == "--exec"), "{args:?}");
    assert!(args
        .iter()
        .any(|a| a == "--ignore-config" || a == "--no-config"));
    assert!(args.iter().any(|a| a == "--no-playlist"));
    let dd = args.iter().position(|a| a == "--").expect("--");
    assert_eq!(
        args[dd + 1..],
        [format!("https://www.youtube.com/watch?v={ID}")]
    );
}

#[test]
fn fetch_info_ok() {
    let f = Fake::new("info_ok");
    let info = fetch_info(&f.exe, None, &url(), &never()).unwrap();
    assert!(!f.argv().iter().any(|a| a.contains("js-runtimes")));
    assert_eq!(info.id, ID);
    assert_eq!(info.title, "Café \"live\" / test");
    assert_eq!(info.duration, Some(Duration::from_millis(212_500)));
    assert!(info.thumbnail.unwrap().starts_with("https://i.ytimg.com/"));
    let args = f.argv();
    assert_common(&args);
    assert!(args.iter().any(|a| a == "--dump-single-json"));
}

#[test]
fn fetch_info_errors_are_mapped() {
    let f = Fake::new("info_private");
    match fetch_info(&f.exe, None, &url(), &never()) {
        Err(DlError::Unavailable(m)) => assert!(m.contains("private"), "{m}"),
        other => panic!("{other:?}"),
    }
    let f = Fake::new("info_age");
    assert!(matches!(
        fetch_info(&f.exe, None, &url(), &never()),
        Err(DlError::Unavailable(_))
    ));
}

#[test]
fn fetch_info_caps_output() {
    let f = Fake::new("info_huge");
    match fetch_info(&f.exe, None, &url(), &never()) {
        Err(DlError::Ytdlp(m)) => assert!(m.contains("too much"), "{m}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn fetch_info_cancel_kills_tree() {
    let f = Fake::new("sleep");
    let cancel = never();
    let c = cancel.clone();
    let pidfile = f.dir.path().join("pid");
    std::thread::spawn(move || {
        let t = Instant::now();
        while !pidfile.exists() && t.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        c.store(true, Ordering::SeqCst);
    });
    let start = Instant::now();
    assert_eq!(
        fetch_info(&f.exe, None, &url(), &cancel),
        Err(DlError::Cancelled)
    );
    assert!(start.elapsed() < Duration::from_secs(15));
    let pid = f.grandchild_pid().expect("grandchild pid");
    let t = Instant::now();
    while alive(pid) && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!alive(pid), "grandchild sleep {pid} survived cancel");
}

#[test]
fn already_cancelled_does_not_start() {
    let f = Fake::new("info_ok");
    let cancel = Arc::new(AtomicBool::new(true));
    assert_eq!(
        fetch_info(&f.exe, None, &url(), &cancel),
        Err(DlError::Cancelled)
    );
    assert!(!f.dir.path().join("argv.txt").exists());
}

#[test]
fn missing_binary_is_io_error() {
    let r = fetch_info(Path::new("/nonexistent/yt-dlp"), None, &url(), &never());
    assert!(matches!(r, Err(DlError::Io(_))), "{r:?}");
}

#[test]
fn download_ok_with_progress() {
    let f = Fake::new("dl_ok");
    let work = tempfile::tempdir().unwrap();
    let ffmpeg = f.dir.path().join("ffmpeg");
    let deno = f.dir.path().join("deno");
    let mut seen = Vec::new();
    let out = download(
        &f.exe,
        &ffmpeg,
        Some(&deno),
        &url(),
        work.path(),
        &never(),
        &mut |p| seen.push(p.fraction),
    )
    .unwrap();
    assert_eq!(
        out,
        work.path()
            .canonicalize()
            .unwrap()
            .join(format!("{ID}.mp4"))
    );
    assert!(out.is_file());
    assert!(seen.windows(2).all(|w| w[0] < w[1]), "monotonic: {seen:?}");
    assert_eq!(seen.last(), Some(&1.0));
    assert!(seen.iter().any(|&x| (x - 0.45).abs() < 1e-3), "{seen:?}");
    assert!(seen.iter().any(|&x| (x - 0.95).abs() < 1e-3), "{seen:?}");

    let args = f.argv();
    assert_common(&args);
    let after = |flag: &str| args[args.iter().position(|x| x == flag).unwrap() + 1].clone();
    assert_eq!(after("--ffmpeg-location"), ffmpeg.to_str().unwrap());
    assert_eq!(after("--merge-output-format"), "mp4");
    assert_eq!(after("--js-runtimes"), format!("deno:{}", deno.display()));
    assert_eq!(after("--output"), "%(id)s.%(ext)s");
    assert_eq!(
        Path::new(&after("--paths")),
        work.path().canonicalize().unwrap()
    );
    // yt-dlp's temp folder was inside the work folder and is gone with its
    // `_MEI*` leftover.
    assert_eq!(
        f.temp_env(),
        work.path().canonicalize().unwrap().join(".tmp")
    );
    let left: Vec<_> = std::fs::read_dir(work.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, [std::ffi::OsString::from(format!("{ID}.mp4"))]);
}

#[test]
fn download_finds_file_without_print() {
    let f = Fake::new("dl_noprint");
    let work = tempfile::tempdir().unwrap();
    let out = download(
        &f.exe,
        Path::new("ffmpeg"),
        None,
        &url(),
        work.path(),
        &never(),
        &mut |_| {},
    )
    .unwrap();
    assert!(out.ends_with(format!("{ID}.mp4")));
}

#[test]
fn download_rejects_file_outside_work_dir() {
    for mode in ["dl_outside", "dl_symlink"] {
        let f = Fake::new(mode);
        let work = tempfile::tempdir().unwrap();
        let r = download(
            &f.exe,
            Path::new("ffmpeg"),
            None,
            &url(),
            work.path(),
            &never(),
            &mut |_| {},
        );
        assert!(matches!(r, Err(DlError::Ytdlp(_))), "{mode}: {r:?}");
    }
}

#[test]
fn download_error_cleans_partials() {
    let f = Fake::new("dl_fail");
    let work = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("keep.txt"), "x").unwrap();
    let r = download(
        &f.exe,
        Path::new("ffmpeg"),
        None,
        &url(),
        work.path(),
        &never(),
        &mut |_| {},
    );
    assert!(matches!(r, Err(DlError::Unavailable(_))), "{r:?}");
    let left: Vec<_> = std::fs::read_dir(work.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["keep.txt"]);
}

#[test]
fn download_cancel_kills_and_cleans() {
    let f = Fake::new("dl_sleep");
    let work = tempfile::tempdir().unwrap();
    let cancel = never();
    let mut progressed = false;
    let c = cancel.clone();
    let r = download(
        &f.exe,
        Path::new("ffmpeg"),
        None,
        &url(),
        work.path(),
        &cancel,
        &mut |p| {
            progressed = true;
            assert!(p.fraction > 0.0 && p.fraction < 0.1);
            c.store(true, Ordering::SeqCst);
        },
    );
    assert_eq!(r, Err(DlError::Cancelled));
    assert!(progressed);
    assert_eq!(
        std::fs::read_dir(work.path()).unwrap().count(),
        0,
        "partials and the killed yt-dlp's temp leftovers removed"
    );
    assert!(f
        .temp_env()
        .starts_with(work.path().canonicalize().unwrap()));
    if let Some(pid) = f.grandchild_pid() {
        let t = Instant::now();
        while alive(pid) && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(pid));
    }
}

#[test]
fn download_needs_existing_work_dir() {
    let f = Fake::new("dl_ok");
    let r = download(
        &f.exe,
        Path::new("ffmpeg"),
        None,
        &url(),
        Path::new("/nonexistent/work"),
        &never(),
        &mut |_| {},
    );
    assert!(matches!(r, Err(DlError::Io(_))));
}

#[test]
fn version_and_update() {
    let f = Fake::new("info_ok");
    assert_eq!(ytdlp_version(&f.exe).unwrap(), "2026.01.01");
    assert_eq!(update_ytdlp(&f.exe).unwrap(), "2026.12.12");
    assert_eq!(ytdlp_version(&f.exe).unwrap(), "2026.12.12");
    let all = std::fs::read_to_string(f.dir.path().join("argv.txt.all")).unwrap();
    assert!(all.lines().any(|a| a == "-U"));

    let f = Fake::new("update_fail");
    assert!(matches!(update_ytdlp(&f.exe), Err(DlError::Ytdlp(_))));
    let f = Fake::new("broken");
    assert!(ytdlp_version(&f.exe).is_err());
}

#[test]
fn updatable_copy_lifecycle() {
    let data = tempfile::tempdir().unwrap();
    let bundled = Fake::with_version("info_ok", "2026.01.01");

    // Missing: copied, executable.
    let copy = ensure_updatable_copy(&bundled.exe, data.path()).unwrap();
    assert_eq!(copy, data.path().join("bin").join("yt-dlp"));
    let mode = std::fs::metadata(&copy).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755);
    assert_eq!(ytdlp_version(&copy).unwrap(), "2026.01.01");

    // Updated copy is newer than bundled: kept.
    assert_eq!(update_ytdlp(&copy).unwrap(), "2026.12.12");
    assert_eq!(
        ensure_updatable_copy(&bundled.exe, data.path()).unwrap(),
        copy
    );
    assert_eq!(ytdlp_version(&copy).unwrap(), "2026.12.12");

    // Newer app bundle than the copy: re-copied.
    std::fs::remove_file(copy.with_extension("version")).ok();
    std::fs::write(format!("{}.version", copy.display()), "2026.02.01\n").unwrap();
    // Versions are remembered per binary (size + mtime): make the copy a
    // different file, as a real older copy would be.
    let mut body = std::fs::read(&copy).unwrap();
    body.extend_from_slice(b"\n# older copy\n");
    std::fs::write(&copy, body).unwrap();
    let newer = Fake::with_version("info_ok", "2026.06.01");
    ensure_updatable_copy(&newer.exe, data.path()).unwrap();
    std::fs::remove_file(format!("{}.version", copy.display())).unwrap();
    assert_eq!(ytdlp_version(&copy).unwrap(), "2026.06.01");

    // Broken copy: replaced.
    std::fs::write(&copy, "#!/bin/sh\nexit 1\n").unwrap();
    ensure_updatable_copy(&bundled.exe, data.path()).unwrap();
    assert_eq!(ytdlp_version(&copy).unwrap(), "2026.01.01");
}

#[test]
fn info_and_version_use_a_private_temp_folder_that_is_removed() {
    let f = Fake::new("info_ok");
    fetch_info(&f.exe, None, &url(), &never()).unwrap();
    let tmp = f.temp_env();
    assert!(tmp
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("clipcutter-ytdlp-"));
    assert!(!tmp.exists(), "{} left behind", tmp.display());
    ytdlp_version(&f.exe).unwrap();
    let tmp2 = f.temp_env();
    assert_ne!(tmp, tmp2);
    assert!(!tmp2.exists());
}

#[test]
fn updatable_copy_concurrent_and_no_temp_leftovers() {
    let data = tempfile::tempdir().unwrap();
    let bundled = Fake::with_version("info_ok", "2026.01.01");
    let copy = data.path().join("bin").join("yt-dlp");
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..6)
            .map(|_| s.spawn(|| ensure_updatable_copy(&bundled.exe, data.path())))
            .collect();
        for h in hs {
            assert_eq!(h.join().unwrap().unwrap(), copy);
        }
    });
    assert_eq!(ytdlp_version(&copy).unwrap(), "2026.01.01");
    let names: Vec<String> = std::fs::read_dir(data.path().join("bin"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        // The bundled binary's version stamp is not a leftover.
        .filter(|n| n != ".bundled-yt-dlp-version")
        .collect();
    assert_eq!(names, ["yt-dlp"], "temp files left: {names:?}");
}
