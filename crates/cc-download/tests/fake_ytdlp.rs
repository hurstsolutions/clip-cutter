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
fn version_and_update() {
    let f = Fake::new("info_ok");
    assert_eq!(ytdlp_version(&f.exe).unwrap(), "2026.01.01");
    let mut lines = Vec::new();
    assert_eq!(
        update_ytdlp(&f.exe, &mut |l| lines.push(l)).unwrap(),
        "2026.12.12"
    );
    let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
    for want in [
        "Current version: stable@2026.01.01 from yt-dlp/yt-dlp",
        "Updating to stable@2026.12.12 from yt-dlp/yt-dlp ...",
        "Updated yt-dlp to stable@2026.12.12 from yt-dlp/yt-dlp",
        "yt-dlp is now version 2026.12.12",
    ] {
        assert!(texts.contains(&want), "{want} not in {texts:#?}");
    }
    assert_eq!(ytdlp_version(&f.exe).unwrap(), "2026.12.12");
    let all = std::fs::read_to_string(f.dir.path().join("argv.txt.all")).unwrap();
    assert!(all.lines().any(|a| a == "-U"));

    let f = Fake::new("update_fail");
    let mut lines = Vec::new();
    let e = update_ytdlp(&f.exe, &mut |l| lines.push(l)).unwrap_err();
    assert!(matches!(e.base(), DlError::Ytdlp(_)), "{e:?}");
    // The whole `yt-dlp -U` output is logged, also on failure.
    assert!(lines
        .iter()
        .any(|l| l.text.contains("Unable to obtain version info")));
    assert!(lines
        .iter()
        .any(|l| l.text.contains("[debug] Fetching release info: <url>")));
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

/// A copy that hangs when run and records that it was run in `marker`.
fn hanging_copy(copy: &Path, marker: &Path) {
    std::fs::write(
        copy,
        format!("#!/bin/sh\n: > '{}'\nsleep 60\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(copy, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Build 4's copies (no record, same version as the bundled binary, hanging on Intel Macs)
/// are replaced on the first start of a newer build without being run.
#[test]
fn copy_without_record_is_replaced_without_running_it() {
    let data = tempfile::tempdir().unwrap();
    let bundled = Fake::with_version("info_ok", "2026.12.12");
    let bin = data.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let copy = bin.join("yt-dlp");
    let marker = data.path().join("ran");
    hanging_copy(&copy, &marker);
    let t = Instant::now();
    assert_eq!(
        ensure_updatable_copy(&bundled.exe, data.path()).unwrap(),
        copy
    );
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    assert!(!marker.exists(), "the old copy was run");
    assert_eq!(
        std::fs::read(&copy).unwrap(),
        std::fs::read(&bundled.exe).unwrap()
    );
    let rec = std::fs::read_to_string(bin.join(".copied-from")).unwrap();
    assert!(rec.ends_with("copied\n"), "{rec}");
}

#[test]
fn copy_is_kept_while_the_bundled_binary_is_unchanged() {
    let data = tempfile::tempdir().unwrap();
    let bundled = Fake::with_version("info_ok", "2026.12.12");
    let copy = ensure_updatable_copy(&bundled.exe, data.path()).unwrap();
    let mut body = std::fs::read(&copy).unwrap();
    body.extend_from_slice(b"\n# still the copy\n");
    std::fs::write(&copy, &body).unwrap();
    ensure_updatable_copy(&bundled.exe, data.path()).unwrap();
    assert_eq!(std::fs::read(&copy).unwrap(), body, "copy was replaced");
}

#[test]
fn app_update_replaces_a_copy_that_was_never_updated() {
    let data = tempfile::tempdir().unwrap();
    let bundled = Fake::with_version("info_ok", "2026.12.12");
    let copy = ensure_updatable_copy(&bundled.exe, data.path()).unwrap();
    let marker = data.path().join("ran");
    hanging_copy(&copy, &marker);
    // A new app build: same version, different file.
    let mut body = std::fs::read(&bundled.exe).unwrap();
    body.extend_from_slice(b"\n# build 5\n");
    std::fs::write(&bundled.exe, &body).unwrap();
    let t = Instant::now();
    ensure_updatable_copy(&bundled.exe, data.path()).unwrap();
    assert!(t.elapsed() < Duration::from_secs(10));
    assert!(!marker.exists(), "the old copy was run");
    assert_eq!(std::fs::read(&copy).unwrap(), body);
}

#[test]
fn app_update_keeps_a_copy_updated_with_dash_u_if_newer() {
    let data = tempfile::tempdir().unwrap();
    let bundled = Fake::with_version("info_ok", "2026.01.01");
    let copy = ensure_updatable_copy(&bundled.exe, data.path()).unwrap();
    assert_eq!(
        update_ytdlp(&copy, &mut activity::discard).unwrap(),
        "2026.12.12"
    );
    let rec = std::fs::read_to_string(data.path().join("bin/.copied-from")).unwrap();
    assert!(rec.ends_with("updated\n"), "{rec}");
    let copied = std::fs::read(&copy).unwrap();
    // New app build with an older yt-dlp than the updated copy: the copy stays.
    let older = Fake::with_version("info_ok", "2026.06.01");
    ensure_updatable_copy(&older.exe, data.path()).unwrap();
    assert_eq!(std::fs::read(&copy).unwrap(), copied);
    assert_eq!(ytdlp_version(&copy).unwrap(), "2026.12.12");
    // ... and a newer one replaces it (today's version comparison).
    let newer = Fake::with_version("info_ok", "2027.01.01");
    ensure_updatable_copy(&newer.exe, data.path()).unwrap();
    std::fs::remove_file(format!("{}.version", copy.display())).ok();
    assert_eq!(ytdlp_version(&copy).unwrap(), "2027.01.01");
}

#[test]
fn dash_u_with_nothing_newer_does_not_mark_the_copy_updated() {
    let data = tempfile::tempdir().unwrap();
    let bundled = Fake::with_version("update_none", "2026.12.12");
    let copy = ensure_updatable_copy(&bundled.exe, data.path()).unwrap();
    let record = data.path().join("bin/.copied-from");
    let before = std::fs::read_to_string(&record).unwrap();
    assert!(!before.ends_with("updated\n"), "{before}");
    assert_eq!(
        update_ytdlp(&copy, &mut activity::discard).unwrap(),
        "2026.12.12"
    );
    assert_eq!(std::fs::read_to_string(&record).unwrap(), before);
    // So a new app build (same version, another file) still replaces the copy.
    let mut body = std::fs::read(&bundled.exe).unwrap();
    body.extend_from_slice(b"\n# build 6\n");
    std::fs::write(&bundled.exe, &body).unwrap();
    ensure_updatable_copy(&bundled.exe, data.path()).unwrap();
    assert_eq!(std::fs::read(&copy).unwrap(), body);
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
    assert_eq!(
        update_ytdlp(&copy, &mut activity::discard).unwrap(),
        "2026.12.12"
    );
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
        // The bundled binary's version stamp and the copy record are not leftovers.
        .filter(|n| n != ".bundled-yt-dlp-version" && n != ".copied-from")
        .collect();
    assert_eq!(names, ["yt-dlp"], "temp files left: {names:?}");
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
