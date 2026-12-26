//! Integration tests against a fake yt-dlp (tests/fixtures/fake-yt-dlp.sh).
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cc_core::activity::{self, ActivityLine, Level, Source};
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

    /// Every run's argv, oldest first.
    fn all_calls(&self) -> Vec<Vec<String>> {
        let all = std::fs::read_to_string(self.dir.path().join("argv.txt.all")).unwrap_or_default();
        all.split("\u{1}\n")
            .filter(|c| !c.is_empty())
            .map(|c| c.lines().map(String::from).collect())
            .collect()
    }

    fn calls(&self) -> usize {
        self.all_calls().len()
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
    let ffmpeg = f.dir.path().join("ffmpeg");
    let got = fetch_info(
        &f.exe,
        Some(&ffmpeg),
        None,
        &url(),
        &never(),
        &mut activity::discard,
    )
    .unwrap();
    // The whole JSON is kept, for the download.
    assert!(got.json.contains("\"formats\": []"), "{}", got.json);
    let info = got.info;
    assert!(!f.argv().iter().any(|a| a.contains("js-runtimes")));
    assert_eq!(info.id, ID);
    assert_eq!(info.title, "Café \"live\" / test");
    assert_eq!(info.duration, Some(Duration::from_millis(212_500)));
    assert!(info.thumbnail.unwrap().starts_with("https://i.ytimg.com/"));
    let args = f.argv();
    assert_common(&args);
    assert!(args.iter().any(|a| a == "--dump-single-json"));
    let at = args.iter().position(|a| a == "--ffmpeg-location").unwrap();
    assert_eq!(args[at + 1], ffmpeg.to_str().unwrap());
}

#[test]
fn fetch_info_is_verbose_and_logs_cleaned_lines() {
    let f = Fake::new("info_verbose");
    let mut lines: Vec<ActivityLine> = Vec::new();
    fetch_info(&f.exe, None, None, &url(), &never(), &mut |l| lines.push(l)).unwrap();
    assert!(f.argv().iter().any(|a| a == "-v"));
    let find = |t: &str| {
        lines
            .iter()
            .find(|l| l.text.contains(t))
            .unwrap_or_else(|| panic!("{t} not in {lines:#?}"))
            .clone()
    };
    assert_eq!(find("[debug] yt-dlp version").level, Level::Debug);
    let page = find("Downloading webpage");
    assert_eq!((page.level, page.source), (Level::Info, Source::YtDlp));
    assert_eq!(page.text, format!("[youtube] {ID}: Downloading webpage"));
    assert_eq!(find("Solving JS challenges").source, Source::Deno);
    assert_eq!(find("WARNING:").level, Level::Warn);
    let url_line = find("Invoking http downloader");
    assert_eq!(
        url_line.text,
        "[debug] Invoking http downloader on \"<url>\""
    );
    assert!(
        !lines.iter().any(|l| l.text.contains("SECRET")),
        "{lines:#?}"
    );
    assert!(lines.iter().any(|l| l.text.contains("Cookie: [hidden]")));
    assert!(lines.iter().all(|l| !l.text.contains('\u{1b}')));
    let first = &lines[0];
    assert_eq!(first.source, Source::App);
    assert!(
        first.text.contains("gives up after 180 s")
            && first
                .text
                .contains(&format!("https://www.youtube.com/watch?v={ID}")),
        "{first:?}"
    );
    assert!(lines.last().unwrap().text.starts_with("yt-dlp answered in"));
}

#[test]
fn fetch_info_errors_are_mapped() {
    let f = Fake::new("info_private");
    let mut lines = Vec::new();
    let e = fetch_info(&f.exe, None, None, &url(), &never(), &mut |l| lines.push(l)).unwrap_err();
    match e.base() {
        DlError::Unavailable(m) => assert!(m.contains("private"), "{m}"),
        other => panic!("{other:?}"),
    }
    // yt-dlp's own stderr is kept with the error and was logged as it ran.
    assert!(e.output().unwrap().contains("Private video"), "{e:?}");
    assert!(lines
        .iter()
        .any(|l| l.level == Level::Error && l.text.contains("Private video")));
    assert!(lines
        .iter()
        .any(|l| l.source == Source::App && l.text.contains("exited with code 1")));
    let f = Fake::new("info_age");
    assert!(matches!(
        fetch_info(&f.exe, None, None, &url(), &never(), &mut activity::discard)
            .map_err(|e| e.base().clone()),
        Err(DlError::Unavailable(_))
    ));
}

#[test]
fn fetch_info_caps_output() {
    let f = Fake::new("info_huge");
    match fetch_info(&f.exe, None, None, &url(), &never(), &mut activity::discard)
        .map_err(|e| e.base().clone())
    {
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
        fetch_info(&f.exe, None, None, &url(), &cancel, &mut activity::discard),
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
        fetch_info(&f.exe, None, None, &url(), &cancel, &mut activity::discard),
        Err(DlError::Cancelled)
    );
    assert!(!f.dir.path().join("argv.txt").exists());
}

#[test]
fn missing_binary_is_io_error() {
    let r = fetch_info(
        Path::new("/nonexistent/yt-dlp"),
        None,
        None,
        &url(),
        &never(),
        &mut activity::discard,
    );
    assert!(matches!(r, Err(DlError::Io(_))), "{r:?}");
}

#[test]
fn download_ok_with_progress() {
    let f = Fake::new("dl_ok");
    let work = tempfile::tempdir().unwrap();
    let ffmpeg = f.dir.path().join("ffmpeg");
    let deno = f.dir.path().join("deno");
    let mut seen = Vec::new();
    let mut steps = Vec::new();
    let mut lines = Vec::new();
    let out = download(
        &f.exe,
        &ffmpeg,
        Some(&deno),
        &url(),
        None,
        work.path(),
        &never(),
        &mut |p| {
            seen.push(p.fraction);
            steps.push(p);
        },
        &mut |l| lines.push(l),
    )
    .unwrap();
    // Plain-words steps with sizes, speed and time left.
    let msgs: Vec<String> = steps.iter().map(|p| p.describe()).collect();
    assert!(
        msgs.contains(&"Downloading video (1 of 2): 500 B of 1 KB, 250 B/s, about 2 s left".into()),
        "{msgs:#?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.starts_with("Downloading audio (2 of 2)")),
        "{msgs:#?}"
    );
    assert!(
        msgs.contains(&"Merging video and audio into one file".into()),
        "{msgs:#?}"
    );
    let mid = steps
        .iter()
        .find(|p| p.downloaded_bytes == Some(500))
        .unwrap();
    assert_eq!(
        (
            mid.total_bytes,
            mid.speed_bps,
            mid.eta_secs,
            mid.stream,
            mid.streams
        ),
        (Some(1000), Some(250.0), Some(2.0), 1, 2)
    );
    // QA build 5: once merging, the last stream's numbers are gone and the step stays
    // "Merging" (it went back to "Downloading audio (2 of 2)" with stale numbers).
    let merge_at = msgs.iter().position(|m| m.starts_with("Merging")).unwrap();
    for p in &steps[merge_at..] {
        assert!(p.merging, "{msgs:#?}");
        assert_eq!(
            (p.downloaded_bytes, p.total_bytes, p.speed_bps, p.eta_secs),
            (None, None, None, None)
        );
    }
    assert_eq!(steps.last().unwrap().fraction, 1.0);
    assert!(lines
        .iter()
        .any(|l| l.progress && l.text.starts_with("Downloading video")));
    assert!(lines.iter().any(|l| l.text.contains("[Merger]")));
    assert!(!lines
        .iter()
        .any(|l| l.text.contains("CCPROG") || l.text.contains("CCFILE")));
    seen.dedup();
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
        None,
        work.path(),
        &never(),
        &mut |_| {},
        &mut activity::discard,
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
            None,
            work.path(),
            &never(),
            &mut |_| {},
            &mut activity::discard,
        );
        assert!(matches!(r, Err(DlError::Ytdlp(_))), "{mode}: {r:?}");
    }
}

#[test]
fn download_error_keeps_ytdlp_output() {
    let f = Fake::new("dl_fail");
    let work = tempfile::tempdir().unwrap();
    let e = download(
        &f.exe,
        Path::new("ffmpeg"),
        None,
        &url(),
        None,
        work.path(),
        &never(),
        &mut |_| {},
        &mut activity::discard,
    )
    .unwrap_err();
    assert!(matches!(e.base(), DlError::Unavailable(_)), "{e:?}");
    assert!(e.output().unwrap().contains("removed by the uploader"));
    assert_eq!(e.to_string(), e.base().to_string());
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
        None,
        work.path(),
        &never(),
        &mut |_| {},
        &mut activity::discard,
    );
    assert!(
        matches!(
            r.as_ref().map_err(DlError::base),
            Err(DlError::Unavailable(_))
        ),
        "{r:?}"
    );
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
        None,
        work.path(),
        &cancel,
        &mut |p| {
            progressed = true;
            assert!(p.fraction > 0.0 && p.fraction < 0.1);
            c.store(true, Ordering::SeqCst);
        },
        &mut activity::discard,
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
        None,
        Path::new("/nonexistent/work"),
        &never(),
        &mut |_| {},
        &mut activity::discard,
    );
    assert!(matches!(r, Err(DlError::Io(_))));
}

#[test]
fn version_of_a_good_and_a_broken_build() {
    let f = Fake::new("info_ok");
    assert_eq!(ytdlp_version(&f.exe).unwrap(), "2026.01.01");
    let f = Fake::new("broken");
    assert!(ytdlp_version(&f.exe).is_err());
}

#[test]
fn version_check_times_a_tool() {
    let f = Fake::new("info_ok");
    let v = version_check(&f.exe, "--version", Duration::from_secs(30));
    assert_eq!(v.result, Ok("2026.01.01".to_string()));
    assert!(v.elapsed < Duration::from_secs(30));
    let f = Fake::new("broken");
    let v = version_check(&f.exe, "--version", Duration::from_secs(30));
    let e = v.result.unwrap_err();
    assert!(e.contains("code 1") && e.contains("broken install"), "{e}");
    let v = version_check(
        Path::new("/nonexistent/deno"),
        "--version",
        Duration::from_secs(5),
    );
    assert!(v.result.unwrap_err().contains("could not start deno"));
}

#[test]
fn info_and_version_use_a_private_temp_folder_that_is_removed() {
    let f = Fake::new("info_ok");
    fetch_info(&f.exe, None, None, &url(), &never(), &mut activity::discard).unwrap();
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

/// A script that hangs when run and records that it was run in `marker`.
fn hanging(path: &Path, marker: &Path) {
    std::fs::write(
        path,
        format!("#!/bin/sh\n: > '{}'\nsleep 60\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A bundled onedir folder: the fake as launcher, `_internal/`, and the manifest
/// fetch-sidecars.mjs writes (`zip_sha` identifies the build).
struct Bundle {
    _fake: Fake,
    dir: PathBuf,
}

fn bundle(version: &str, zip_sha: &str) -> Bundle {
    let fake = Fake::with_version("info_ok", version);
    let dir = fake.dir.path().join("yt-dlp-onedir");
    std::fs::create_dir_all(dir.join("_internal")).unwrap();
    std::fs::write(dir.join("_internal/base_library.zip"), "lib").unwrap();
    std::fs::copy(&fake.exe, launcher_in(&dir)).unwrap();
    std::fs::write(
        dir.join("clipcutter-bundle.json"),
        format!(
            r#"{{"version":"{version}","asset":"x.zip","sha256":"{zip_sha}","launcher":"{}"}}"#,
            launcher_name()
        ),
    )
    .unwrap();
    Bundle { _fake: fake, dir }
}

fn record(data: &Path) -> serde_json::Value {
    let t = std::fs::read_to_string(data.join("yt-dlp/active.json")).unwrap();
    serde_json::from_str(&t).unwrap()
}

fn entries(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// Windows and Linux: always a version folder (`ensure_updatable_copy` there).
fn ensure(bundle_dir: &Path, data: &Path) -> Result<PathBuf, DlError> {
    ensure_ytdlp(bundle_dir, data, RunFrom::Copy)
}

/// macOS: the bundle itself unless an update is installed.
fn ensure_mac(bundle_dir: &Path, data: &Path) -> Result<PathBuf, DlError> {
    ensure_ytdlp(bundle_dir, data, RunFrom::BundleUnlessUpdated)
}

/// The single-file copy of earlier builds (which hung on Intel Macs) is removed on the
/// first start without being run, and the bundled folder is copied in its place.
#[test]
fn first_start_copies_the_bundle_and_removes_the_old_single_file_copy() {
    let data = tempfile::tempdir().unwrap();
    let b = bundle("2026.12.12", "aa");
    let bin = data.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let marker = data.path().join("ran");
    hanging(&bin.join("yt-dlp"), &marker);
    std::fs::write(bin.join(".copied-from"), "1\n2\ncopied\n").unwrap();
    std::fs::write(bin.join(".bundled-yt-dlp-version"), "1\n2\n2026.12.12\n").unwrap();
    let t = Instant::now();
    let copy = ensure(&b.dir, data.path()).unwrap();
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    assert!(!marker.exists(), "the old copy was run");
    assert!(!bin.exists());
    let dir = data.path().join("yt-dlp/2026.12.12");
    assert_eq!(copy, launcher_in(&dir));
    assert_eq!(
        std::fs::read(&copy).unwrap(),
        std::fs::read(launcher_in(&b.dir)).unwrap()
    );
    assert!(dir.join("_internal/base_library.zip").is_file());
    let mode = std::fs::metadata(&copy).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755);
    let r = record(data.path());
    assert_eq!(r["active"]["folder"], "2026.12.12");
    assert_eq!(r["active"]["origin"], "bundle");
    assert_eq!(r["active"]["bundle_id"], "sha256:aa");
    assert_eq!(r["confirmed"], true);
    let a = active_ytdlp(data.path()).unwrap();
    assert_eq!(a.origin, Origin::Bundle);
    assert_eq!(a.version, "2026.12.12");
    assert_eq!(
        entries(&data.path().join("yt-dlp")),
        [".lock", "2026.12.12", "active.json"]
    );
}

#[test]
fn the_copy_is_kept_while_the_bundle_is_unchanged() {
    let data = tempfile::tempdir().unwrap();
    let b = bundle("2026.12.12", "aa");
    let copy = ensure(&b.dir, data.path()).unwrap();
    let marker = copy.parent().unwrap().join("_internal/still-mine");
    std::fs::write(&marker, "x").unwrap();
    assert_eq!(ensure(&b.dir, data.path()).unwrap(), copy);
    assert!(marker.exists(), "the folder was replaced");
}

/// An app update with another bundled build replaces a copy from the bundle without
/// running the old one, even for the same version (a rebuilt bundle).
#[test]
fn an_app_update_replaces_a_copy_from_the_bundle() {
    let data = tempfile::tempdir().unwrap();
    let b = bundle("2026.12.12", "aa");
    let copy = ensure(&b.dir, data.path()).unwrap();
    let marker = data.path().join("ran");
    hanging(&copy, &marker);
    let b2 = bundle("2026.12.12", "bb");
    let t = Instant::now();
    let new = ensure(&b2.dir, data.path()).unwrap();
    assert!(t.elapsed() < Duration::from_secs(10));
    assert!(!marker.exists(), "the old copy was run");
    assert_eq!(new, launcher_in(&data.path().join("yt-dlp/2026.12.12-2")));
    assert_eq!(record(data.path())["active"]["bundle_id"], "sha256:bb");
    // The old folder went once the new one had run.
    assert_eq!(
        entries(&data.path().join("yt-dlp")),
        [".lock", "2026.12.12-2", "active.json"]
    );
}

/// Make the active folder look like it came from "Update yt-dlp".
fn mark_updated(data: &Path, version: &str) -> PathBuf {
    let root = data.join("yt-dlp");
    let dir = root.join(version);
    std::fs::create_dir_all(dir.join("_internal")).unwrap();
    let f = Fake::with_version("info_ok", version);
    std::fs::copy(&f.exe, launcher_in(&dir)).unwrap();
    // The fake logs into its own folder: keep it for the rest of the test.
    std::mem::forget(f);
    let mut r = record(data);
    r["previous"] = r["active"].clone();
    r["active"] = serde_json::json!({"folder": version, "version": version, "origin": "update"});
    r["confirmed"] = serde_json::json!(false);
    std::fs::write(root.join("active.json"), r.to_string()).unwrap();
    launcher_in(&dir)
}

#[test]
fn an_updated_copy_stays_unless_the_bundle_is_newer() {
    let data = tempfile::tempdir().unwrap();
    let b = bundle("2026.01.01", "aa");
    ensure(&b.dir, data.path()).unwrap();
    let updated = mark_updated(data.path(), "2026.12.12");
    // Next start: the update runs once, then the bundle copy (previous) is removed.
    assert_eq!(ensure(&b.dir, data.path()).unwrap(), updated);
    assert_eq!(record(data.path())["confirmed"], true);
    assert!(!data.path().join("yt-dlp/2026.01.01").exists());
    // An app build with an older yt-dlp keeps the update ...
    let older = bundle("2026.06.01", "bb");
    assert_eq!(ensure(&older.dir, data.path()).unwrap(), updated);
    assert_eq!(active_ytdlp(data.path()).unwrap().origin, Origin::Update);
    // ... a newer one replaces it.
    let newer = bundle("2027.01.01", "cc");
    let copy = ensure(&newer.dir, data.path()).unwrap();
    assert_eq!(copy, launcher_in(&data.path().join("yt-dlp/2027.01.01")));
    assert_eq!(ytdlp_version(&copy).unwrap(), "2027.01.01");
    assert_eq!(active_ytdlp(data.path()).unwrap().origin, Origin::Bundle);
}

/// A new folder that does not run: back to the previous one (the newest good one).
#[test]
fn a_broken_update_falls_back_to_the_previous_folder() {
    let data = tempfile::tempdir().unwrap();
    let b = bundle("2026.01.01", "aa");
    let good = ensure(&b.dir, data.path()).unwrap();
    let bad = mark_updated(data.path(), "2026.12.12");
    std::fs::write(&bad, "#!/bin/sh\nexit 1\n").unwrap();
    assert_eq!(ensure(&b.dir, data.path()).unwrap(), good);
    let r = record(data.path());
    assert_eq!(r["active"]["folder"], "2026.01.01");
    assert_eq!(r["confirmed"], true);
    assert!(!data.path().join("yt-dlp/2026.12.12").exists());
    // A broken active folder with nothing to go back to: a fresh copy of the bundle.
    std::fs::write(&good, "#!/bin/sh\nexit 1\n").unwrap();
    let fresh = ensure(&b.dir, data.path()).unwrap();
    assert_eq!(ytdlp_version(&fresh).unwrap(), "2026.01.01");
    assert_ne!(fresh, good);
    // An app update whose bundled build does not run: the working folder stays.
    let broken = bundle("2026.02.02", "dd");
    std::fs::write(launcher_in(&broken.dir), "#!/bin/sh\nexit 1\n").unwrap();
    assert_eq!(ensure(&broken.dir, data.path()).unwrap(), fresh);
    // Nothing that runs at all is an error (the app then runs the bundled one directly).
    let empty = tempfile::tempdir().unwrap();
    assert!(ensure(&broken.dir, empty.path()).is_err());
}

/// The bundled build runs, but nothing runs from the app data folder (a policy that blocks
/// programs there): every start fails over to the bundled copy, and must not leave another
/// full copy behind each time.
#[test]
fn copies_that_never_run_do_not_pile_up() {
    let data = tempfile::tempdir().unwrap();
    let b = bundle("2026.12.12", "aa");
    std::fs::write(
        launcher_in(&b.dir),
        "#!/bin/sh\ncase \"$0\" in */yt-dlp-onedir/*) echo 2026.12.12;; *) exit 1;; esac\n",
    )
    .unwrap();
    for _ in 0..3 {
        assert!(ensure(&b.dir, data.path()).is_err());
        let names = entries(&data.path().join("yt-dlp"));
        let folders: Vec<_> = names.iter().filter(|n| n.starts_with("2026")).collect();
        assert_eq!(folders.len(), 1, "{names:?}");
        assert_eq!(record(data.path())["active"]["folder"], **folders[0]);
    }
}

/// After a start where no copy could run, later starts with the same bundled build do not
/// copy it again; an app update (another bundled build) or "Use the bundled yt-dlp" retries.
#[test]
fn a_copy_that_cannot_run_is_not_retried_until_the_app_changes() {
    let data = tempfile::tempdir().unwrap();
    let only_bundle =
        "#!/bin/sh\ncase \"$0\" in */yt-dlp-onedir/*) echo 2026.12.12;; *) exit 1;; esac\n";
    let b = bundle("2026.12.12", "aa");
    std::fs::write(launcher_in(&b.dir), only_bundle).unwrap();
    assert!(ensure(&b.dir, data.path()).is_err());
    let root = data.path().join("yt-dlp");
    assert!(root.join("copy-failed.json").is_file());
    let before = record(data.path());
    // Make any new copy visible: the next start must not make one.
    let e = ensure(&b.dir, data.path()).unwrap_err().to_string();
    assert!(e.contains("not tried again"), "{e}");
    assert_eq!(record(data.path()), before);
    // Another bundled build: tried again (and fails again here).
    let b2 = bundle("2026.12.12", "bb");
    std::fs::write(launcher_in(&b2.dir), only_bundle).unwrap();
    let e = ensure(&b2.dir, data.path()).unwrap_err().to_string();
    assert!(!e.contains("not tried again"), "{e}");
    assert_eq!(record(data.path())["active"]["bundle_id"], "sha256:bb");
    // A build whose copies run: works, and the marker goes.
    let good = bundle("2026.12.12", "cc");
    ensure(&good.dir, data.path()).unwrap();
    assert!(!root.join("copy-failed.json").exists());
}

/// Write an updated folder for `version` as the only one, as macOS has it after an update.
fn install_update_only(data: &Path, version: &str) -> PathBuf {
    let root = data.join("yt-dlp");
    let dir = root.join(version);
    std::fs::create_dir_all(dir.join("_internal")).unwrap();
    std::fs::write(dir.join("_internal/lib.so"), "lib").unwrap();
    let f = Fake::with_version("info_ok", version);
    std::fs::copy(&f.exe, launcher_in(&dir)).unwrap();
    std::mem::forget(f);
    let r = serde_json::json!({"schema": 1, "confirmed": false,
        "active": {"folder": version, "version": version, "origin": "update"}});
    std::fs::write(root.join("active.json"), r.to_string()).unwrap();
    launcher_in(&dir)
}

/// The file hashes of an updated folder: recorded (the first start after an older build
/// that did not record them), then checked before every run; a change means the bundle.
#[test]
fn a_changed_updated_folder_is_not_run() {
    let data = tempfile::tempdir().unwrap();
    let b = bundle("2026.01.01", "aa");
    ensure(&b.dir, data.path()).unwrap();
    let updated = mark_updated(data.path(), "2026.12.12");
    assert_eq!(ensure(&b.dir, data.path()).unwrap(), updated);
    let files = record(data.path())["active"]["files"].clone();
    assert!(files[launcher_name()].is_string(), "{files}");
    // Every run checks them.
    assert!(
        version_check(&updated, "--version", Duration::from_secs(10))
            .result
            .is_ok()
    );
    let extra = updated.parent().unwrap().join("_internal/planted.dylib");
    std::fs::write(&extra, "evil").unwrap();
    let r = version_check(&updated, "--version", Duration::from_secs(10)).result;
    let e = r.unwrap_err();
    assert!(
        e.contains("could not start yt-dlp") && e.contains("_internal/planted.dylib was added"),
        "{e}"
    );
    // The next start: a fresh copy of the bundle instead.
    let fresh = ensure(&b.dir, data.path()).unwrap();
    assert_ne!(fresh, updated);
    assert_eq!(active_ytdlp(data.path()).unwrap().origin, Origin::Bundle);
}

/// macOS: no copy of the bundle is made; an update runs from its folder while its files are
/// unchanged; otherwise the bundle runs again.
#[test]
fn macos_runs_the_bundle_unless_updated() {
    let data = tempfile::tempdir().unwrap();
    let b = bundle("2026.01.01", "aa");
    assert_eq!(
        ensure_mac(&b.dir, data.path()).unwrap(),
        launcher_in(&b.dir)
    );
    let root = data.path().join("yt-dlp");
    assert_eq!(entries(&root), [".lock"]);
    // A copy left by an earlier build is removed.
    ensure(&b.dir, data.path()).unwrap();
    assert_eq!(
        ensure_mac(&b.dir, data.path()).unwrap(),
        launcher_in(&b.dir)
    );
    assert_eq!(entries(&root), [".lock"]);
    // An update is used, its hashes recorded and checked.
    let updated = install_update_only(data.path(), "2026.12.12");
    assert_eq!(ensure_mac(&b.dir, data.path()).unwrap(), updated);
    assert_eq!(ensure_mac(&b.dir, data.path()).unwrap(), updated);
    std::fs::write(
        updated.parent().unwrap().join("_internal/lib.so"),
        "changed",
    )
    .unwrap();
    let e = ensure_mac(&b.dir, data.path()).unwrap_err().to_string();
    assert!(
        e.contains("_internal/lib.so was changed") && e.contains("bundled"),
        "{e}"
    );
    assert_eq!(entries(&root), [".lock"]);
    assert_eq!(
        ensure_mac(&b.dir, data.path()).unwrap(),
        launcher_in(&b.dir)
    );
    // An app with a newer bundled yt-dlp than the update: the bundle.
    install_update_only(data.path(), "2026.12.12");
    let newer = bundle("2027.01.01", "bb");
    assert_eq!(
        ensure_mac(&newer.dir, data.path()).unwrap(),
        launcher_in(&newer.dir)
    );
}

#[test]
fn use_the_bundled_ytdlp_again() {
    let data = tempfile::tempdir().unwrap();
    let b = bundle("2026.01.01", "aa");
    ensure(&b.dir, data.path()).unwrap();
    let updated = mark_updated(data.path(), "2026.12.12");
    assert_eq!(ensure(&b.dir, data.path()).unwrap(), updated);
    let back = use_bundled_ytdlp(&b.dir, data.path(), RunFrom::Copy).unwrap();
    assert_ne!(back, updated);
    assert_eq!(ytdlp_version(&back).unwrap(), "2026.01.01");
    let a = active_ytdlp(data.path()).unwrap();
    assert_eq!(a.origin, Origin::Bundle);
    assert!(a.confirmed);
    assert!(!updated.exists());
    // It stays at the next start.
    assert_eq!(ensure(&b.dir, data.path()).unwrap(), back);
    // macOS: back to the bundle itself.
    let updated = install_update_only(data.path(), "2026.12.12");
    assert_eq!(ensure_mac(&b.dir, data.path()).unwrap(), updated);
    assert_eq!(
        use_bundled_ytdlp(&b.dir, data.path(), RunFrom::BundleUnlessUpdated).unwrap(),
        launcher_in(&b.dir)
    );
    assert_eq!(entries(&data.path().join("yt-dlp")), [".lock"]);
}

#[test]
fn missing_bundle_is_an_error() {
    let data = tempfile::tempdir().unwrap();
    assert!(ensure(Path::new("/nonexistent/yt-dlp-onedir"), data.path()).is_err());
}

#[test]
fn updatable_copy_concurrent_and_no_temp_leftovers() {
    let data = tempfile::tempdir().unwrap();
    let b = bundle("2026.01.01", "aa");
    let want = launcher_in(&data.path().join("yt-dlp/2026.01.01"));
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..6)
            .map(|_| s.spawn(|| ensure(&b.dir, data.path())))
            .collect();
        for h in hs {
            assert_eq!(h.join().unwrap().unwrap(), want);
        }
    });
    assert_eq!(ytdlp_version(&want).unwrap(), "2026.01.01");
    assert_eq!(
        entries(&data.path().join("yt-dlp")),
        [".lock", "2026.01.01", "active.json"],
        "temp files left"
    );
}

/// The info JSON the fake look-up prints, as the app keeps it.
fn info_json() -> String {
    format!(r#"{{"id": "{ID}", "title": "T", "duration": 5, "_type": "video", "formats": []}}"#)
}

#[test]
fn download_from_info_json_does_not_look_up_again() {
    let f = Fake::new("dl_ok");
    let work = tempfile::tempdir().unwrap();
    let deno = f.dir.path().join("deno");
    let mut lines = Vec::new();
    let out = download(
        &f.exe,
        Path::new("/opt/ff/ffmpeg"),
        Some(&deno),
        &url(),
        Some(&info_json()),
        work.path(),
        &never(),
        &mut |_| {},
        &mut |l| lines.push(l),
    )
    .unwrap();
    assert!(out.ends_with(format!("{ID}.mp4")));
    let args = f.argv();
    // One run, from the file: no URL, no `--`.
    assert_eq!(f.calls(), 1);
    assert!(
        !args.iter().any(|a| a == "--" || a.contains("youtube.com")),
        "{args:?}"
    );
    let at = args.iter().position(|a| a == "--load-info-json").unwrap();
    let file = Path::new(&args[at + 1]);
    assert!(file.is_absolute());
    assert_eq!(file, work.path().canonicalize().unwrap().join(".info.json"));
    // The fake saw the file while it ran (it was private), and it is gone afterwards.
    assert_eq!(
        std::fs::read_to_string(f.dir.path().join("argv.txt.json"))
            .unwrap()
            .trim(),
        info_json()
    );
    assert_eq!(
        std::fs::read_to_string(f.dir.path().join("argv.txt.json.mode"))
            .unwrap()
            .trim(),
        "600"
    );
    assert!(!file.exists());
    for flag in [
        "--ignore-config",
        "--no-plugin-dirs",
        "--no-exec",
        "--no-cookies",
        "--restrict-filenames",
        "--no-playlist",
    ] {
        assert!(args.iter().any(|a| a == flag), "missing {flag}");
    }
    let after = |flag: &str| args[args.iter().position(|x| x == flag).unwrap() + 1].clone();
    assert!(after("-f").contains("vcodec!^=av01"));
    assert_eq!(after("--ffmpeg-location"), "/opt/ff/ffmpeg");
    assert_eq!(after("--js-runtimes"), format!("deno:{}", deno.display()));
    assert_eq!(
        f.temp_env(),
        work.path().canonicalize().unwrap().join(".tmp")
    );
    assert!(
        lines.iter().any(|l| l.text.contains("no new look-up")),
        "{lines:#?}"
    );
}

#[test]
fn stale_info_json_falls_back_to_the_link_once() {
    let f = Fake::new("dl_stale");
    let work = tempfile::tempdir().unwrap();
    let mut lines = Vec::new();
    let out = download(
        &f.exe,
        Path::new("ffmpeg"),
        None,
        &url(),
        Some(&info_json()),
        work.path(),
        &never(),
        &mut |_| {},
        &mut |l| lines.push(l),
    )
    .unwrap();
    assert!(out.ends_with(format!("{ID}.mp4")));
    let all = f.all_calls();
    assert_eq!(all.len(), 2, "{all:#?}");
    assert!(all[0].iter().any(|a| a == "--load-info-json"));
    assert_common(&all[1]);
    assert!(!all[1].iter().any(|a| a == "--load-info-json"));
    let why = lines
        .iter()
        .find(|l| l.text.contains("Trying once more from the link"))
        .unwrap_or_else(|| panic!("{lines:#?}"));
    assert_eq!(why.level, Level::Warn);
    assert!(why.text.contains("HTTP Error 403"), "{}", why.text);
    let left: Vec<_> = std::fs::read_dir(work.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, [std::ffi::OsString::from(format!("{ID}.mp4"))]);
}

#[test]
fn other_failures_from_info_json_are_not_retried() {
    let f = Fake::new("dl_fail");
    let work = tempfile::tempdir().unwrap();
    let e = download(
        &f.exe,
        Path::new("ffmpeg"),
        None,
        &url(),
        Some(&info_json()),
        work.path(),
        &never(),
        &mut |_| {},
        &mut activity::discard,
    )
    .unwrap_err();
    assert!(matches!(e.base(), DlError::Unavailable(_)), "{e:?}");
    assert_eq!(f.calls(), 1);
    // A stale fallback that fails too reports the second failure, and stops there.
    let f = Fake::new("dl_stale_always");
    let e = download(
        &f.exe,
        Path::new("ffmpeg"),
        None,
        &url(),
        Some(&info_json()),
        work.path(),
        &never(),
        &mut |_| {},
        &mut activity::discard,
    )
    .unwrap_err();
    assert!(e.to_string().contains("403"), "{e}");
    assert_eq!(f.calls(), 2);
    assert_eq!(std::fs::read_dir(work.path()).unwrap().count(), 0);
}

// --- preview for the "Pick on video" tab ---------------------------------------------

fn preview(
    f: &Fake,
    store: &PreviewStore,
    info: Option<&str>,
    limits: PreviewLimits,
    cancel: &Arc<AtomicBool>,
    lines: &mut Vec<ActivityLine>,
) -> Result<PathBuf, DlError> {
    let dir = store.prepare().unwrap();
    download_preview(
        &f.exe,
        Path::new("/opt/ff/ffmpeg"),
        None,
        &url(),
        info,
        Some(Duration::from_secs(5)),
        &dir,
        limits,
        cancel,
        &mut |_| {},
        &mut |l| lines.push(l),
    )
}

#[test]
fn preview_downloads_from_the_saved_info_into_the_private_folder() {
    let f = Fake::new("preview_ok");
    let root = tempfile::tempdir().unwrap();
    let store = PreviewStore::new(root.path());
    let mut lines = Vec::new();
    let mut seen = Vec::new();
    let dir = store.prepare().unwrap();
    let out = download_preview(
        &f.exe,
        Path::new("/opt/ff/ffmpeg"),
        None,
        &url(),
        Some(&info_json()),
        Some(Duration::from_secs(5)),
        &dir,
        PreviewLimits::default(),
        &never(),
        &mut |p| seen.push(p.fraction),
        &mut |l| lines.push(l),
    )
    .unwrap();
    assert_eq!(out, dir.join(format!("{ID}.mp4")));
    assert_eq!(seen.last(), Some(&1.0));
    assert!(seen.iter().any(|x| (x - 0.5).abs() < 1e-3), "{seen:?}");
    // One run, from the saved JSON (no new look-up), with the safety flags and a small format.
    let args = f.argv();
    assert_eq!(f.calls(), 1);
    assert!(
        !args.iter().any(|a| a == "--" || a.contains("youtube.com")),
        "{args:?}"
    );
    let after = |flag: &str| args[args.iter().position(|x| x == flag).unwrap() + 1].clone();
    assert_eq!(after("-f"), PREVIEW_FORMAT);
    assert_eq!(after("--max-filesize"), PREVIEW_MAX_BYTES.to_string());
    assert_eq!(Path::new(&after("--paths")), dir);
    assert_eq!(
        Path::new(&after("--load-info-json")),
        dir.join(".info.json")
    );
    for flag in [
        "--ignore-config",
        "--no-plugin-dirs",
        "--no-exec",
        "--no-cookies",
    ] {
        assert!(args.iter().any(|a| a == flag), "missing {flag}");
    }
    assert_eq!(
        std::fs::read_to_string(f.dir.path().join("argv.txt.json.mode"))
            .unwrap()
            .trim(),
        "600"
    );
    // Only the preview is left in the folder (the JSON copy and yt-dlp's temp folder are gone).
    let left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, [std::ffi::OsString::from(format!("{ID}.mp4"))]);
    assert_eq!(f.temp_env(), dir.join(".tmp"));
    let kept = store.keep(ID, &out).unwrap();
    assert_eq!(store.served(&out), Some(kept.path));
    assert!(
        lines
            .iter()
            .any(|l| l.text.starts_with("Preview: Downloading video")),
        "{lines:#?}"
    );
    assert!(
        lines.iter().any(|l| l.text.starts_with("Preview ready")),
        "{lines:#?}"
    );
    // Without saved info it asks yt-dlp with the canonical URL after `--`.
    let f = Fake::new("preview_ok");
    preview(
        &f,
        &store,
        None,
        PreviewLimits::default(),
        &never(),
        &mut lines,
    )
    .unwrap();
    assert_common(&f.argv());
    store.clear();
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn preview_size_cap() {
    let root = tempfile::tempdir().unwrap();
    let store = PreviewStore::new(root.path());
    let small = PreviewLimits {
        max_bytes: 1000,
        max_duration: PREVIEW_MAX_DURATION,
    };
    let mut lines = Vec::new();
    // Growing past the cap: stopped (the process tree is killed) and nothing is left.
    let f = Fake::new("preview_grows");
    let cancel = never();
    let t = Instant::now();
    let e = preview(&f, &store, None, small, &cancel, &mut lines).unwrap_err();
    assert_eq!(e, DlError::TooBig(PREVIEW_TOO_BIG.into()));
    assert!(t.elapsed() < Duration::from_secs(20));
    if let Some(pid) = f.grandchild_pid() {
        // the kill can take a moment to land on a busy machine
        let t = Instant::now();
        while alive(pid) && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(pid), "the sleeping child was killed");
    }
    let dir = store.dir().unwrap();
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    // A finished file over the cap is deleted.
    let f = Fake::new("preview_bigfile");
    let e = preview(&f, &store, None, small, &never(), &mut lines).unwrap_err();
    assert_eq!(e, DlError::TooBig(PREVIEW_TOO_BIG.into()));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    // yt-dlp's own skips (max-filesize, the duration filter) give the same plain messages.
    let f = Fake::new("preview_skip_size");
    let e = preview(
        &f,
        &store,
        None,
        PreviewLimits::default(),
        &never(),
        &mut lines,
    )
    .unwrap_err();
    assert_eq!(e, DlError::TooBig(PREVIEW_TOO_BIG.into()));
    let f = Fake::new("preview_skip_filter");
    let e = preview(
        &f,
        &store,
        None,
        PreviewLimits::default(),
        &never(),
        &mut lines,
    )
    .unwrap_err();
    assert_eq!(e, DlError::TooBig(PREVIEW_TOO_LONG.into()));
}

#[test]
fn preview_outside_the_folder_is_refused_and_cancel_stops_it() {
    let root = tempfile::tempdir().unwrap();
    let store = PreviewStore::new(root.path());
    let mut lines = Vec::new();
    let f = Fake::new("preview_outside");
    let e = preview(
        &f,
        &store,
        None,
        PreviewLimits::default(),
        &never(),
        &mut lines,
    )
    .unwrap_err();
    assert!(matches!(e, DlError::Ytdlp(_)), "{e:?}");
    assert!(store.get(ID).is_none());
    // Cancel (a job started): killed, folder emptied.
    let f = Fake::new("sleep");
    let cancel = never();
    let c = cancel.clone();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        c.store(true, Ordering::SeqCst);
    });
    let e = preview(
        &f,
        &store,
        None,
        PreviewLimits::default(),
        &cancel,
        &mut lines,
    )
    .unwrap_err();
    stopper.join().unwrap();
    assert_eq!(e, DlError::Cancelled);
    assert_eq!(std::fs::read_dir(store.dir().unwrap()).unwrap().count(), 0);
}

fn part(a: u64, b: u64, to_end: bool) -> Section {
    Section {
        start: Duration::from_millis(a),
        end: Duration::from_millis(b),
        to_end,
    }
}

#[test]
fn download_sections_one_file_each_in_order() {
    let f = Fake::new("dl_sections");
    let work = tempfile::tempdir().unwrap();
    let ffmpeg = f.dir.path().join("ffmpeg");
    let mut steps = Vec::new();
    let mut lines = Vec::new();
    let parts = [part(0, 15_000, false), part(295_500, 310_000, true)];
    let files = download_sections(
        &f.exe,
        &ffmpeg,
        None,
        &url(),
        Some(&format!(r#"{{"id": "{ID}", "title": "T"}}"#)),
        &parts,
        work.path(),
        &never(),
        &mut |p| steps.push(p),
        &mut |l| lines.push(l),
    )
    .unwrap();
    let w = work.path().canonicalize().unwrap();
    assert_eq!(
        files,
        [
            w.join(format!("{ID}.0.mp4")),
            w.join(format!("{ID}.295.5.mp4"))
        ]
    );
    let argv = f.argv();
    assert!(argv
        .windows(2)
        .any(|x| x == ["--download-sections", "*0-15"]));
    assert!(argv
        .windows(2)
        .any(|x| x == ["--download-sections", "*295.5-inf"]));
    assert!(argv.contains(&"--load-info-json".to_string()));
    let msgs: Vec<String> = steps.iter().map(|p| p.describe()).collect();
    assert!(
        msgs.iter()
            .any(|m| m.starts_with("Downloading part 1 of 2")),
        "{msgs:#?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.starts_with("Downloading part 2 of 2")),
        "{msgs:#?}"
    );
    let fr: Vec<f32> = steps.iter().map(|p| p.fraction).collect();
    assert!(fr.windows(2).all(|w| w[0] <= w[1]), "{fr:?}");
    assert_eq!(fr.last(), Some(&1.0));
    // ffmpeg's key=value lines are progress, not log lines.
    assert!(
        !lines.iter().any(|l| l.text.contains("out_time_us")),
        "{lines:#?}"
    );
    assert!(lines
        .iter()
        .any(|l| l.text.contains("Downloading part 2 of 2 (295.5-inf)")));
    assert!(lines
        .iter()
        .any(|l| l.text.contains("(only the 2 selected parts)")));
}

#[test]
fn download_sections_missing_part_is_an_error_and_cleans_up() {
    let f = Fake::new("dl_sections_missing");
    let work = tempfile::tempdir().unwrap();
    let ffmpeg = f.dir.path().join("ffmpeg");
    let e = download_sections(
        &f.exe,
        &ffmpeg,
        None,
        &url(),
        None,
        &[part(0, 15_000, false), part(20_000, 30_000, false)],
        work.path(),
        &never(),
        &mut |_| {},
        &mut |_| {},
    )
    .unwrap_err();
    assert!(
        e.to_string().contains("part 1 of 2 (0-15) was not found"),
        "{e}"
    );
    let left: Vec<_> = std::fs::read_dir(work.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .filter(|n| n.to_string_lossy().starts_with(ID))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn download_sections_refused_once_is_tried_again_after_a_wait() {
    let f = Fake::new("dl_sections_403_once");
    let work = tempfile::tempdir().unwrap();
    let ffmpeg = f.dir.path().join("ffmpeg");
    let mut lines = Vec::new();
    let t = Instant::now();
    let files = download_sections(
        &f.exe,
        &ffmpeg,
        None,
        &url(),
        Some(&format!(r#"{{"id": "{ID}", "title": "T"}}"#)),
        &[part(10_000, 20_000, false)],
        work.path(),
        &never(),
        &mut |_| {},
        &mut |l| lines.push(l),
    )
    .unwrap();
    assert_eq!(files.len(), 1);
    assert!(t.elapsed() >= SECTION_RETRY_DELAY);
    // Both runs from the saved info: no new look-up.
    let calls = f.all_calls();
    assert_eq!(calls.len(), 2);
    assert!(calls
        .iter()
        .all(|c| c.contains(&"--load-info-json".to_string())));
    assert!(
        lines.iter().any(
            |l| l.text.contains("YouTube refused the download of the parts")
                && l.text.contains("Trying again in 5 s")
        ),
        "{lines:#?}"
    );
    // ffmpeg's own reason is in the log.
    assert!(lines
        .iter()
        .any(|l| l.text.contains("Server returned 403 Forbidden")));
}
