//! End-to-end tests against the real ffmpeg/ffprobe on PATH. Skipped when they are missing.
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cc_core::*;

const FFMPEG: &str = "ffmpeg";
const FFPROBE: &str = "ffprobe";

fn tools_available() -> bool {
    let ok = |p: &str| {
        Command::new(p)
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };
    let found = ok(FFMPEG) && ok(FFPROBE);
    if !found {
        eprintln!("ffmpeg/ffprobe not on PATH; skipping integration test");
    }
    found
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "cc-core-e2e-{}-{}-{}",
            std::process::id(),
            tag,
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 12 s test video, 320x240 at 30 fps, with a 440 Hz tone unless `audio` is false.
fn make_input(dir: &Path, audio: bool) -> PathBuf {
    let out = dir.join(if audio {
        "input.mp4"
    } else {
        "input-silent.mp4"
    });
    let mut c = Command::new(FFMPEG);
    c.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-n"]);
    c.args([
        "-f",
        "lavfi",
        "-i",
        "testsrc2=duration=12:size=320x240:rate=30",
    ]);
    if audio {
        c.args(["-f", "lavfi", "-i", "sine=frequency=440:duration=12"]);
    }
    c.args([
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p",
    ]);
    if audio {
        c.args(["-c:a", "aac"]);
    }
    c.arg(&out);
    let st = c.stdin(Stdio::null()).status().unwrap();
    assert!(st.success(), "could not generate test input");
    out
}

fn secs(v: f64) -> Duration {
    Duration::from_millis((v * 1000.0).round() as u64)
}

fn plan(
    ranges: &str,
    mode: OutputMode,
    fi: bool,
    fo: bool,
    bw: bool,
    d: f64,
    info: &MediaInfo,
) -> EditPlan {
    EditPlan {
        ranges: parse_ranges(ranges, Some(info.duration)).unwrap(),
        mode,
        transitions: Transitions {
            fade_in: fi,
            fade_out: fo,
            between: bw,
            duration: secs(d),
        },
    }
}

/// Run all jobs and return each output's probed info.
fn run_all(jobs: &[FfmpegJob]) -> Vec<MediaInfo> {
    let cancel = Arc::new(AtomicBool::new(false));
    jobs.iter()
        .map(|j| {
            let mut seen = Vec::new();
            run_ffmpeg(Path::new(FFMPEG), j, &cancel, &mut |p| seen.push(p)).unwrap();
            assert_eq!(seen.last(), Some(&1.0));
            assert!(
                seen.windows(2).all(|w| w[0] <= w[1]),
                "progress not monotonic: {seen:?}"
            );
            assert!(j.output.is_file());
            probe(Path::new(FFPROBE), &j.output).unwrap()
        })
        .collect()
}

fn assert_secs(got: Duration, want: f64) {
    let g = got.as_secs_f64();
    assert!(
        (g - want).abs() <= 0.1,
        "duration {g:.3} s, expected {want:.3} s ±0.1"
    );
}

#[test]
fn probe_reads_input() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("probe");
    let info = probe(Path::new(FFPROBE), &make_input(&t.0, true)).unwrap();
    assert_secs(info.duration, 12.0);
    assert!(info.has_audio);
    assert_eq!((info.width, info.height, info.fps), (320, 240, (30, 1)));
    let silent = probe(Path::new(FFPROBE), &make_input(&t.0, false)).unwrap();
    assert!(!silent.has_audio);
    let e = probe(Path::new(FFPROBE), &t.0.join("missing.mp4")).unwrap_err();
    assert!(matches!(e, CoreError::Probe(_)), "{e}");
}

#[test]
fn separate_clips_with_fades() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("separate");
    let input = make_input(&t.0, true);
    let info = probe(Path::new(FFPROBE), &input).unwrap();
    let out = t.0.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let p = plan(
        "0:01 - 0:04\n0:06.5 - 0:08, 9 - end",
        OutputMode::Separate,
        true,
        true,
        false,
        0.5,
        &info,
    );
    let jobs = build_jobs(&input, &out, "Test: video", &p, &info).unwrap();
    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[0].output, out.join("Test video - clip 01.mp4"));
    let outs = run_all(&jobs);
    for (o, want) in outs.iter().zip([3.0, 1.5, 3.0]) {
        assert_secs(o.duration, want);
        assert!(o.has_audio);
        assert_eq!((o.width, o.height), (320, 240));
    }
    // Building again does not reuse taken names.
    let again = build_jobs(&input, &out, "Test: video", &p, &info).unwrap();
    assert_eq!(again[0].output, out.join("Test video - clip 01 (2).mp4"));
}

#[test]
fn joined_with_dissolves() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("joined");
    let input = make_input(&t.0, true);
    let info = probe(Path::new(FFPROBE), &input).unwrap();
    // Out of order on purpose.
    let p = plan(
        "6-9\n0-3\n3-6",
        OutputMode::Joined,
        true,
        true,
        true,
        0.5,
        &info,
    );
    let jobs = build_jobs(&input, &t.0, "joined", &p, &info).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].expected_duration, secs(8.0));
    let o = &run_all(&jobs)[0];
    assert_secs(o.duration, 8.0);
    assert!(o.has_audio);
}

#[test]
fn joined_concat_without_dissolves() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("concat");
    let input = make_input(&t.0, true);
    let info = probe(Path::new(FFPROBE), &input).unwrap();
    let p = plan(
        "1-3.5; 8 - 10",
        OutputMode::Joined,
        false,
        false,
        false,
        1.0,
        &info,
    );
    let jobs = build_jobs(&input, &t.0, "concat", &p, &info).unwrap();
    assert_secs(run_all(&jobs)[0].duration, 4.5);
}

#[test]
fn whole_video_remux_and_fades() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("whole");
    let input = make_input(&t.0, true);
    let info = probe(Path::new(FFPROBE), &input).unwrap();
    let out = t.0.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let p = plan("", OutputMode::Separate, false, false, false, 1.0, &info);
    let jobs = build_jobs(&input, &out, "whole", &p, &info).unwrap();
    assert_eq!(jobs[0].output, out.join("whole.mp4"));
    let o = &run_all(&jobs)[0];
    assert_secs(o.duration, 12.0);
    assert!(o.has_audio);
    let p = plan("", OutputMode::Joined, true, true, false, 1.0, &info);
    let jobs = build_jobs(&input, &out, "whole", &p, &info).unwrap();
    assert_eq!(jobs[0].output, out.join("whole (2).mp4"));
    assert_secs(run_all(&jobs)[0].duration, 12.0);
}

#[test]
fn video_only_input() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("silent");
    let input = make_input(&t.0, false);
    let info = probe(Path::new(FFPROBE), &input).unwrap();
    assert!(!info.has_audio);
    let p = plan(
        "0-3\n4-7\n8-11",
        OutputMode::Joined,
        true,
        true,
        true,
        0.5,
        &info,
    );
    let jobs = build_jobs(&input, &t.0, "silent", &p, &info).unwrap();
    let o = &run_all(&jobs)[0];
    assert_secs(o.duration, 8.0);
    assert!(!o.has_audio);
    let p = plan("2-4", OutputMode::Separate, true, false, false, 0.5, &info);
    let jobs = build_jobs(&input, &t.0, "silent", &p, &info).unwrap();
    assert_secs(run_all(&jobs)[0].duration, 2.0);
    let p = plan("", OutputMode::Separate, false, false, false, 0.5, &info);
    let jobs = build_jobs(&input, &t.0, "silent", &p, &info).unwrap();
    assert_secs(run_all(&jobs)[0].duration, 12.0);
}

#[test]
fn cancel_kills_and_removes_partial_output() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("cancel");
    let output = t.0.join("endless.mp4");
    // Endless source, so only a cancel can stop it.
    let args = [
        "-nostdin",
        "-hide_banner",
        "-nostats",
        "-loglevel",
        "error",
        "-progress",
        "pipe:1",
        "-n",
        "-re",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x240:rate=30",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
    ];
    let mut args: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
    args.push(output.clone().into());
    let job = FfmpegJob {
        args,
        output: output.clone(),
        expected_duration: secs(60.0),
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let c2 = cancel.clone();
    // Watchdog: cancel anyway if progress never arrives, so the test cannot hang.
    let c3 = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(8));
        c3.store(true, Ordering::SeqCst);
    });
    let mut calls = 0;
    let started = Instant::now();
    let res = run_ffmpeg(Path::new(FFMPEG), &job, &cancel, &mut |p| {
        calls += 1;
        assert!((0.0..=1.0).contains(&p));
        if started.elapsed() > Duration::from_millis(1500) {
            c2.store(true, Ordering::SeqCst);
        }
    });
    assert_eq!(res, Err(CoreError::Cancelled));
    assert!(calls > 0, "no progress reported");
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "cancel took too long"
    );
    assert!(!output.exists(), "partial output left behind");
}

#[test]
fn cancel_from_other_thread() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("cancel2");
    let output = t.0.join("endless.mp4");
    let mut args: Vec<std::ffi::OsString> = [
        "-nostdin",
        "-hide_banner",
        "-nostats",
        "-progress",
        "pipe:1",
        "-n",
        "-re",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x240:rate=30",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
    ]
    .iter()
    .map(Into::into)
    .collect();
    args.push(output.clone().into());
    let job = FfmpegJob {
        args,
        output: output.clone(),
        expected_duration: secs(60.0),
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let c2 = cancel.clone();
    let h = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(800));
        c2.store(true, Ordering::SeqCst);
    });
    let started = Instant::now();
    let res = run_ffmpeg(Path::new(FFMPEG), &job, &cancel, &mut |_| {});
    h.join().unwrap();
    assert_eq!(res, Err(CoreError::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!output.exists());
}

#[test]
fn failure_reports_stderr_and_removes_output() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("fail");
    let input = make_input(&t.0, true);
    let info = probe(Path::new(FFPROBE), &input).unwrap();
    let p = plan("0-3", OutputMode::Separate, false, false, false, 1.0, &info);
    let mut jobs = build_jobs(&t.0.join("missing.mp4"), &t.0, "x", &p, &info).unwrap();
    let job = jobs.remove(0);
    let cancel = Arc::new(AtomicBool::new(false));
    let e = run_ffmpeg(Path::new(FFMPEG), &job, &cancel, &mut |_| {}).unwrap_err();
    match e {
        CoreError::Ffmpeg(m) => assert!(m.contains("missing.mp4"), "{m}"),
        other => panic!("unexpected {other:?}"),
    }
    assert!(!job.output.exists());
}

#[test]
fn never_overwrites_existing_output() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("exists");
    let input = make_input(&t.0, true);
    let info = probe(Path::new(FFPROBE), &input).unwrap();
    let p = plan("0-1", OutputMode::Separate, false, false, false, 1.0, &info);
    let job = build_jobs(&input, &t.0, "x", &p, &info).unwrap().remove(0);
    std::fs::write(&job.output, b"precious").unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let e = run_ffmpeg(Path::new(FFMPEG), &job, &cancel, &mut |_| {}).unwrap_err();
    assert!(matches!(e, CoreError::Ffmpeg(_)));
    assert_eq!(std::fs::read(&job.output).unwrap(), b"precious");
}

#[test]
fn missing_ffmpeg_binary_is_an_error() {
    let t = TempDir::new("nobin");
    let job = FfmpegJob {
        args: vec![],
        output: t.0.join("o.mp4"),
        expected_duration: secs(1.0),
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let e = run_ffmpeg(&t.0.join("no-such-ffmpeg"), &job, &cancel, &mut |_| {}).unwrap_err();
    assert!(e.to_string().contains("could not start ffmpeg"), "{e}");
    let e = probe(&t.0.join("no-such-ffprobe"), &t.0.join("x.mp4")).unwrap_err();
    assert!(matches!(e, CoreError::Probe(_)));
}
