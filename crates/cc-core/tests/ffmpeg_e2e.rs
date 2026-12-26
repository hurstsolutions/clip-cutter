//! End-to-end tests against the real ffmpeg/ffprobe. Skipped when they are missing.
//!
//! Tools: `CC_FFMPEG` / `CC_FFPROBE`, else the bundled sidecars in app/src-tauri/binaries for
//! the host triple (`node scripts/fetch-sidecars.mjs`), else `ffmpeg` / `ffprobe` on PATH.
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cc_core::*;

fn host_triple() -> Option<&'static str> {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("x86_64", "linux") => Some("x86_64-unknown-linux-gnu"),
        ("x86_64", "macos") => Some("x86_64-apple-darwin"),
        ("aarch64", "macos") => Some("aarch64-apple-darwin"),
        ("x86_64", "windows") => Some("x86_64-pc-windows-msvc"),
        _ => None,
    }
}

fn runs(p: &Path) -> bool {
    Command::new(p)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn tool(name: &str, env: &str) -> Option<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let candidates = [
        std::env::var_os(env).map(PathBuf::from),
        host_triple().map(|t| {
            root.join(format!(
                "app/src-tauri/binaries/{name}-{t}{}",
                std::env::consts::EXE_SUFFIX
            ))
        }),
        // Linux names them clipcutter-ffmpeg etc. (tauri.linux.conf.json).
        host_triple().map(|t| root.join(format!("app/src-tauri/binaries/clipcutter-{name}-{t}"))),
        Some(PathBuf::from(name)),
    ];
    candidates.into_iter().flatten().find(|p| runs(p))
}

static TOOLS: std::sync::OnceLock<Option<(PathBuf, PathBuf)>> = std::sync::OnceLock::new();

fn tools() -> Option<&'static (PathBuf, PathBuf)> {
    TOOLS
        .get_or_init(|| Some((tool("ffmpeg", "CC_FFMPEG")?, tool("ffprobe", "CC_FFPROBE")?)))
        .as_ref()
}

fn ffmpeg() -> &'static Path {
    &tools().expect("tools checked").0
}

fn ffprobe() -> &'static Path {
    &tools().expect("tools checked").1
}

fn tools_available() -> bool {
    let found = tools().is_some();
    if !found {
        eprintln!("ffmpeg/ffprobe not found; skipping integration test");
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
    let mut c = Command::new(ffmpeg());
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

/// Generate a test input with arbitrary lavfi inputs and maps.
fn make_custom(out: &Path, args: &[&str]) -> PathBuf {
    let st = Command::new(ffmpeg())
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(out)
        .stdin(Stdio::null())
        .status()
        .unwrap();
    assert!(st.success(), "could not generate {}", out.display());
    out.to_path_buf()
}

/// Build with a work folder next to the outputs.
fn build(input: &Path, out: &Path, stem: &str, p: &EditPlan, info: &MediaInfo) -> Vec<FfmpegJob> {
    let work = out.join("work");
    std::fs::create_dir_all(&work).unwrap();
    build_jobs(input, out, stem, p, info, &work).unwrap()
}

/// Files in `dir` (not recursing), sorted.
fn listing(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// Run all jobs and return each output's probed info. Checks progress is monotonic and ends
/// at 1, that the file is written where the job said, and that no temp files are left.
fn run_all(jobs: &[FfmpegJob]) -> Vec<MediaInfo> {
    let cancel = Arc::new(AtomicBool::new(false));
    jobs.iter()
        .map(|j| {
            let mut seen = Vec::new();
            let got = run_ffmpeg(
                ffmpeg(),
                j,
                &cancel,
                &mut |p, _| seen.push(p),
                &mut activity::discard,
            )
            .unwrap();
            assert_eq!(got, j.output);
            assert_eq!(seen.last(), Some(&1.0));
            assert!(
                seen.windows(2).all(|w| w[0] <= w[1]),
                "progress not monotonic: {seen:?}"
            );
            assert!(j.output.is_file());
            let dir = j.output.parent().unwrap();
            assert!(
                !listing(dir).iter().any(|n| n.starts_with(".ClipCutter-")),
                "temp file left: {:?}",
                listing(dir)
            );
            if let Some(w) = &j.work {
                assert!(!w.exists(), "intermediate folder left behind");
            }
            probe(ffprobe(), &j.output, &mut activity::discard).unwrap()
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

/// (video duration, video frames, audio duration) of a file, from the streams themselves.
fn streams(f: &Path) -> (f64, u64, Option<f64>) {
    let q = |sel: &str, entries: &str| {
        let o = Command::new(ffprobe())
            .args(["-v", "error", "-select_streams", sel, "-count_frames"])
            .args(["-show_entries", entries, "-of", "default=nw=1:nk=1"])
            .arg(f)
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    let v = q("v:0", "stream=duration,nb_read_frames");
    let mut it = v.split_whitespace();
    let vd: f64 = it.next().unwrap().parse().unwrap();
    let frames: u64 = it.next().unwrap().parse().unwrap();
    let a = q("a:0", "stream=duration");
    (vd, frames, a.parse().ok())
}

/// Mean luma (full range 0..255) of video frame `n`.
fn luma(f: &Path, n: u64) -> f64 {
    let o = Command::new(ffmpeg())
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(f)
        .args(["-vf", &format!("select=eq(n\\,{n}),format=gray")])
        .args(["-frames:v", "1", "-f", "rawvideo", "pipe:1"])
        .output()
        .unwrap();
    assert!(!o.stdout.is_empty(), "no frame {n}");
    o.stdout.iter().map(|&b| f64::from(b)).sum::<f64>() / o.stdout.len() as f64
}

#[test]
fn probe_reads_input() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("probe");
    let info = probe(ffprobe(), &make_input(&t.0, true), &mut activity::discard).unwrap();
    assert_secs(info.duration, 12.0);
    assert!(info.has_audio);
    assert_eq!((info.width, info.height, info.fps), (320, 240, (30, 1)));
    let silent = probe(ffprobe(), &make_input(&t.0, false), &mut activity::discard).unwrap();
    assert!(!silent.has_audio);
    let e = probe(ffprobe(), &t.0.join("missing.mp4"), &mut activity::discard).unwrap_err();
    assert!(matches!(e, CoreError::Probe(_)), "{e}");
}

#[test]
fn separate_clips_with_fades() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("separate");
    let input = make_input(&t.0, true);
    let info = probe(ffprobe(), &input, &mut activity::discard).unwrap();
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
    let jobs = build(&input, &out, "Test: video", &p, &info);
    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[0].output, out.join("Test video - clip 01.mp4"));
    let outs = run_all(&jobs);
    for (o, want) in outs.iter().zip([3.0, 1.5, 3.0]) {
        assert_secs(o.duration, want);
        assert!(o.has_audio);
        assert_eq!((o.width, o.height), (320, 240));
    }
    // QA #6: fade out reaches black on the last frame.
    let (_, frames, _) = streams(&jobs[0].output);
    assert_eq!(frames, 90);
    assert!(luma(&jobs[0].output, 0) < 3.0);
    assert!(
        luma(&jobs[0].output, 89) < 3.0,
        "{}",
        luma(&jobs[0].output, 89)
    );
    assert!(luma(&jobs[0].output, 45) > 40.0);
    // Building again does not reuse taken names.
    let again = build(&input, &out, "Test: video", &p, &info);
    assert_eq!(again[0].output, out.join("Test video - clip 01 (2).mp4"));
}

#[test]
fn joined_with_dissolves() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("joined");
    let input = make_input(&t.0, true);
    let info = probe(ffprobe(), &input, &mut activity::discard).unwrap();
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
    let jobs = build(&input, &t.0, "joined", &p, &info);
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].expected_duration, secs(8.0));
    let o = &run_all(&jobs)[0];
    assert_secs(o.duration, 8.0);
    assert!(o.has_audio);
    let (vd, frames, ad) = streams(&jobs[0].output);
    assert_eq!(frames, 240);
    assert!(
        (vd - 8.0).abs() < 0.034 && (ad.unwrap() - 8.0).abs() < 0.034,
        "{vd} {ad:?}"
    );
    assert!(luma(&jobs[0].output, 239) < 3.0, "fade out ends black");
    assert!(listing(&t.0.join("work")).is_empty());
}

#[test]
fn joined_many_ranges_progress_across_passes() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("many");
    let input = make_input(&t.0, true);
    let info = probe(ffprobe(), &input, &mut activity::discard).unwrap();
    let text: String = (0..12)
        .map(|k| format!("{}-{}\n", k % 10, k % 10 + 2))
        .collect();
    let p = plan(&text, OutputMode::Joined, true, true, true, 0.3, &info);
    let jobs = build(&input, &t.0, "many", &p, &info);
    // 12 bodies, 11 tails, 11 heads, 11 dissolves, then the final pass.
    assert_eq!(jobs[0].prepare.len(), 45);
    let o = &run_all(&jobs)[0];
    // 12 x 2 s - 11 x 0.3 s
    assert_secs(o.duration, 20.7);
    let (_, frames, ad) = streams(&jobs[0].output);
    assert_eq!(frames, 12 * 60 - 11 * 9);
    assert!((ad.unwrap() - 20.7).abs() < 0.034);
}

#[test]
fn joined_concat_without_dissolves() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("concat");
    let input = make_input(&t.0, true);
    let info = probe(ffprobe(), &input, &mut activity::discard).unwrap();
    let p = plan(
        "1-3.5; 8 - 10",
        OutputMode::Joined,
        false,
        false,
        false,
        1.0,
        &info,
    );
    let jobs = build(&input, &t.0, "concat", &p, &info);
    assert_secs(run_all(&jobs)[0].duration, 4.5);
    assert_eq!(streams(&jobs[0].output).1, 135);
}

/// QA #3 and #5: audio shorter than video (and the reverse); ranges past where one stream
/// ends. Every clip has its exact length in both streams, in both modes.
#[test]
fn streams_of_different_length_are_padded() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("pad");
    // Video 20 s, audio 12 s.
    let short_audio = make_custom(
        &t.0.join("shortaudio.mp4"),
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=30:duration=20",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=12",
            "-c:a",
            "aac",
        ],
    );
    // Video 12 s, audio 20 s.
    let short_video = make_custom(
        &t.0.join("shortvideo.mp4"),
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=30:duration=12",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=20",
            "-c:a",
            "aac",
        ],
    );
    for (input, ranges) in [
        (&short_audio, "1-4\n14-17\n5-8"),
        (&short_video, "1-4\n14-17\n5-8"),
        (&short_video, "13-16\n18-end"),
    ] {
        let info = probe(ffprobe(), input, &mut activity::discard).unwrap();
        let out = t.0.join(format!("out-{}", listing(&t.0).len()));
        std::fs::create_dir_all(&out).unwrap();
        let lens: Vec<f64> = parse_ranges(ranges, Some(info.duration))
            .unwrap()
            .iter()
            .map(|r| (r.end - r.start).as_secs_f64())
            .collect();
        let n = lens.len() as f64;
        // Joined with dissolves.
        let p = plan(ranges, OutputMode::Joined, true, true, true, 0.5, &info);
        let jobs = build(input, &out, "j", &p, &info);
        run_all(&jobs);
        let want = lens.iter().sum::<f64>() - (n - 1.0) * 0.5;
        let (vd, _, ad) = streams(&jobs[0].output);
        let ad = ad.expect("audio kept");
        assert!(
            (vd - want).abs() < 0.034 && (ad - want).abs() < 0.034,
            "{}: {ranges}: video {vd} audio {ad} want {want}",
            input.display()
        );
        // Separate.
        let p = plan(ranges, OutputMode::Separate, false, true, false, 0.5, &info);
        let jobs = build(input, &out, "s", &p, &info);
        run_all(&jobs);
        for (j, want) in jobs.iter().zip(&lens) {
            let (vd, _, ad) = streams(&j.output);
            let ad = ad.expect("audio kept");
            assert!(
                (vd - want).abs() < 0.034 && (ad - want).abs() < 0.034,
                "{}: video {vd} audio {ad} want {want}",
                j.output.display()
            );
        }
    }
}

/// QA #7: variable frame rate input is not resampled to its average rate.
#[test]
fn vfr_input_keeps_base_rate() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("vfr");
    // 30 fps base with every other frame dropped in the second half: avg < r.
    let input = make_custom(
        &t.0.join("vfr.mp4"),
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=30:duration=10",
            "-vf",
            "select='lt(t,5)+mod(n,2)'",
            "-fps_mode",
            "vfr",
        ],
    );
    let info = probe(ffprobe(), &input, &mut activity::discard).unwrap();
    assert_eq!(info.fps, (30, 1), "{info:?}");
    let p = plan(
        "1-3\n6-9",
        OutputMode::Joined,
        false,
        false,
        true,
        0.5,
        &info,
    );
    let jobs = build(&input, &t.0, "v", &p, &info);
    run_all(&jobs);
    assert_eq!(streams(&jobs[0].output).1, 4 * 30 + 15);
}

#[test]
fn whole_video_remux_and_fades() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("whole");
    let input = make_input(&t.0, true);
    let info = probe(ffprobe(), &input, &mut activity::discard).unwrap();
    let out = t.0.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let p = plan("", OutputMode::Separate, false, false, false, 1.0, &info);
    let jobs = build(&input, &out, "whole", &p, &info);
    assert_eq!(jobs[0].output, out.join("whole.mp4"));
    let o = &run_all(&jobs)[0];
    assert_secs(o.duration, 12.0);
    assert!(o.has_audio);
    let p = plan("", OutputMode::Joined, true, true, false, 1.0, &info);
    let jobs = build(&input, &out, "whole", &p, &info);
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
    let info = probe(ffprobe(), &input, &mut activity::discard).unwrap();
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
    let jobs = build(&input, &t.0, "silent", &p, &info);
    let o = &run_all(&jobs)[0];
    assert_secs(o.duration, 8.0);
    assert!(!o.has_audio);
    let p = plan("2-4", OutputMode::Separate, true, false, false, 0.5, &info);
    let jobs = build(&input, &t.0, "silent", &p, &info);
    assert_secs(run_all(&jobs)[0].duration, 2.0);
    let p = plan("", OutputMode::Separate, false, false, false, 0.5, &info);
    let jobs = build(&input, &t.0, "silent", &p, &info);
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
    let args: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
    let job = endless_job(args, output.clone());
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
    let res = run_ffmpeg(
        ffmpeg(),
        &job,
        &cancel,
        &mut |p, _| {
            calls += 1;
            assert!((0.0..=1.0).contains(&p));
            if started.elapsed() > Duration::from_millis(1500) {
                c2.store(true, Ordering::SeqCst);
            }
        },
        &mut activity::discard,
    );
    assert_eq!(res, Err(CoreError::Cancelled));
    assert!(calls > 0, "no progress reported");
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "cancel took too long"
    );
    assert!(!output.exists(), "partial output left behind");
    assert!(listing(&t.0).is_empty(), "{:?}", listing(&t.0));
}

#[test]
fn cancel_from_other_thread() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("cancel2");
    let output = t.0.join("endless.mp4");
    let args: Vec<std::ffi::OsString> = [
        "-nostdin",
        "-hide_banner",
        "-nostats",
        "-progress",
        "pipe:1",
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
    let job = endless_job(args, output.clone());
    let cancel = Arc::new(AtomicBool::new(false));
    let c2 = cancel.clone();
    let h = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(800));
        c2.store(true, Ordering::SeqCst);
    });
    let started = Instant::now();
    let res = run_ffmpeg(
        ffmpeg(),
        &job,
        &cancel,
        &mut |_, _| {},
        &mut activity::discard,
    );
    h.join().unwrap();
    assert_eq!(res, Err(CoreError::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!output.exists());
    assert!(listing(&t.0).is_empty(), "{:?}", listing(&t.0));
}

#[test]
fn failure_reports_stderr_and_removes_output() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("fail");
    let input = make_input(&t.0, true);
    let info = probe(ffprobe(), &input, &mut activity::discard).unwrap();
    let p = plan("0-3", OutputMode::Separate, false, false, false, 1.0, &info);
    let out = t.0.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let mut jobs = build(&t.0.join("missing.mp4"), &out, "x", &p, &info);
    let job = jobs.remove(0);
    let cancel = Arc::new(AtomicBool::new(false));
    let e = run_ffmpeg(
        ffmpeg(),
        &job,
        &cancel,
        &mut |_, _| {},
        &mut activity::discard,
    )
    .unwrap_err();
    match e {
        CoreError::Ffmpeg(m) => assert!(m.contains("missing.mp4"), "{m}"),
        other => panic!("unexpected {other:?}"),
    }
    assert!(!job.output.exists());
    assert_eq!(listing(&out), ["work"], "temp file left behind");
}

#[test]
fn never_overwrites_existing_output() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("exists");
    let input = make_input(&t.0, true);
    let info = probe(ffprobe(), &input, &mut activity::discard).unwrap();
    let p = plan("0-1", OutputMode::Separate, false, false, false, 1.0, &info);
    let job = build(&input, &t.0, "x", &p, &info).remove(0);
    // Someone takes the name after the job was built.
    std::fs::write(&job.output, b"precious").unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let got = run_ffmpeg(
        ffmpeg(),
        &job,
        &cancel,
        &mut |_, _| {},
        &mut activity::discard,
    )
    .unwrap();
    assert_eq!(got, t.0.join("x - clip 01 (2).mp4"));
    assert!(got.is_file());
    assert_eq!(std::fs::read(&job.output).unwrap(), b"precious");
}

#[test]
fn missing_ffmpeg_binary_is_an_error() {
    let t = TempDir::new("nobin");
    let job = endless_job(vec![], t.0.join("o.mp4"));
    let cancel = Arc::new(AtomicBool::new(false));
    let e = run_ffmpeg(
        &t.0.join("no-such-ffmpeg"),
        &job,
        &cancel,
        &mut |_, _| {},
        &mut activity::discard,
    )
    .unwrap_err();
    assert!(e.to_string().contains("could not start ffmpeg"), "{e}");
    let e = probe(
        &t.0.join("no-such-ffprobe"),
        &t.0.join("x.mp4"),
        &mut activity::discard,
    )
    .unwrap_err();
    assert!(matches!(e, CoreError::Probe(_)));
}

fn endless_job(args: Vec<std::ffi::OsString>, output: PathBuf) -> FfmpegJob {
    FfmpegJob {
        prepare: vec![],
        work: None,
        files: vec![],
        args,
        output,
        expected_duration: secs(60.0),
        label: "Test".into(),
    }
}

/// Security M1: a file that appears at the output path while ffmpeg runs (another app, a
/// sync client) is never deleted or replaced, even when ffmpeg fails.
#[cfg(unix)]
#[test]
fn never_deletes_a_file_created_by_someone_else() {
    use std::os::unix::fs::PermissionsExt;
    let t = TempDir::new("toctou");
    let fake = t.0.join("fake-ffmpeg.sh");
    let output = t.0.join("out").join("My Title - clip 01.mp4");
    std::fs::create_dir_all(output.parent().unwrap()).unwrap();
    // Creates the victim at the output path, then fails like `ffmpeg -n` would.
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\nprintf 'VICTIM DATA' > '{}'\necho 'File exists. Exiting.' >&2\nexit 1\n",
            output.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let job = endless_job(vec!["-n".into()], output.clone());
    let cancel = Arc::new(AtomicBool::new(false));
    let e = run_ffmpeg(&fake, &job, &cancel, &mut |_, _| {}, &mut activity::discard).unwrap_err();
    assert!(matches!(e, CoreError::Ffmpeg(_)), "{e}");
    assert_eq!(std::fs::read(&output).unwrap(), b"VICTIM DATA");
    // Our own temp file is gone; nothing else was touched.
    assert_eq!(
        listing(output.parent().unwrap()),
        ["My Title - clip 01.mp4"]
    );

    // Same when ffmpeg succeeds: the result goes next to the other file.
    std::fs::write(&fake, "#!/bin/sh\nexit 0\n").unwrap();
    let got = run_ffmpeg(&fake, &job, &cancel, &mut |_, _| {}, &mut activity::discard).unwrap();
    assert_eq!(got, output.with_file_name("My Title - clip 01 (2).mp4"));
    assert_eq!(std::fs::read(&output).unwrap(), b"VICTIM DATA");
}

/// The final pass writes `-f mp4 -y` to `part.mp4` in a fresh private hidden folder of the
/// output folder (security N3: never to a path in the shared folder itself), which is gone
/// afterwards.
#[cfg(unix)]
#[test]
fn final_pass_writes_hidden_temp_file() {
    use std::os::unix::fs::PermissionsExt;
    let t = TempDir::new("tmpname");
    let fake = t.0.join("fake-ffmpeg.sh");
    let log = t.0.join("args.txt");
    let mode = t.0.join("mode.txt");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nfor a; do last=$a; done\n\
             ls -ld \"$(dirname \"$last\")\" > '{}'\necho DATA > \"$last\"\n",
            log.display(),
            mode.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = t.0.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let job = endless_job(vec!["-i".into(), "in.mp4".into()], out.join("x.mp4"));
    let cancel = Arc::new(AtomicBool::new(false));
    run_ffmpeg(&fake, &job, &cancel, &mut |_, _| {}, &mut activity::discard).unwrap();
    let args = std::fs::read_to_string(&log).unwrap();
    let args: Vec<&str> = args.lines().collect();
    let n = args.len();
    assert_eq!(&args[n - 4..n - 1], ["-f", "mp4", "-y"]);
    let tmp = Path::new(args[n - 1]);
    assert_eq!(tmp.file_name().unwrap(), "part.mp4");
    let sub = tmp.parent().unwrap();
    assert_eq!(sub.parent().unwrap(), out);
    let name = sub.file_name().unwrap().to_string_lossy();
    assert!(
        name.starts_with(".ClipCutter-") && name.len() == 24,
        "{name}"
    );
    // Only we can create or swap entries in it (no symlink planted in a shared folder).
    let mode = std::fs::read_to_string(&mode).unwrap();
    assert!(mode.starts_with("drwx------"), "{mode}");
    assert_eq!(listing(&out), ["x.mp4"]);
    assert_eq!(std::fs::read(out.join("x.mp4")).unwrap(), b"DATA\n");

    // A link put in place of the part file is never published (or followed by us).
    let victim = t.0.join("victim.txt");
    std::fs::write(&victim, b"ORIG").unwrap();
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\nfor a; do last=$a; done\nrm -f \"$last\"; ln -s '{}' \"$last\"\n",
            victim.display()
        ),
    )
    .unwrap();
    let job = endless_job(vec![], out.join("y.mp4"));
    let e = run_ffmpeg(&fake, &job, &cancel, &mut |_, _| {}, &mut activity::discard).unwrap_err();
    assert!(e.to_string().contains("replaced"), "{e}");
    assert_eq!(listing(&out), ["x.mp4"]);
    assert_eq!(std::fs::read(&victim).unwrap(), b"ORIG");
}

/// Cancel during the intermediate passes of a joined edit removes everything.
#[test]
fn cancel_joined_cleans_intermediates() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("canceljoin");
    let input = make_input(&t.0, true);
    let info = probe(ffprobe(), &input, &mut activity::discard).unwrap();
    let out = t.0.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let text: String = (0..8).map(|k| format!("{k}-{}\n", k + 3)).collect();
    let p = plan(&text, OutputMode::Joined, true, true, true, 0.5, &info);
    let job = build(&input, &out, "c", &p, &info).remove(0);
    let cancel = Arc::new(AtomicBool::new(false));
    let c2 = cancel.clone();
    let res = run_ffmpeg(
        ffmpeg(),
        &job,
        &cancel,
        &mut |p, _| {
            if p > 0.2 {
                c2.store(true, Ordering::SeqCst);
            }
        },
        &mut activity::discard,
    );
    assert_eq!(res, Err(CoreError::Cancelled));
    assert_eq!(listing(&out), ["work"]);
    assert!(listing(&out.join("work")).is_empty());
}

/// Generate a short test input with full control of the encoder options.
fn make_raw(out: &Path, args: &[&str]) -> PathBuf {
    let st = Command::new(ffmpeg())
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .arg(out)
        .stdin(Stdio::null())
        .status()
        .unwrap();
    assert!(st.success(), "could not generate {}", out.display());
    out.to_path_buf()
}

/// One ffprobe entry of the first video stream, e.g. "width".
fn vprop(f: &Path, key: &str) -> String {
    let o = Command::new(ffprobe())
        .args(["-v", "error", "-select_streams", "v:0"])
        .args([
            "-show_entries",
            &format!("stream={key}"),
            "-of",
            "default=nw=1:nk=1",
        ])
        .arg(f)
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

/// Mean of each RGB channel of the last video frame.
fn last_rgb(f: &Path, frames: u64) -> [f64; 3] {
    let o = Command::new(ffmpeg())
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(f)
        .args([
            "-vf",
            &format!(
                "select=eq(n\\,{}),scale=out_range=pc,format=rgb24",
                frames - 1
            ),
        ])
        .args(["-frames:v", "1", "-f", "rawvideo", "pipe:1"])
        .output()
        .unwrap();
    assert!(!o.stdout.is_empty());
    let mut sum = [0f64; 3];
    for px in o.stdout.chunks(3) {
        for c in 0..3 {
            sum[c] += f64::from(px[c]);
        }
    }
    let n = (o.stdout.len() / 3) as f64;
    sum.map(|s| s / n)
}

/// QA: odd frame sizes (853x481, 1919x1079) failed in every re-encode mode with
/// "[libx264] width not divisible by 2". Now one column/row is added (edge repeated).
#[test]
fn odd_frame_sizes_in_every_mode() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("odd");
    let input = make_raw(
        &t.0.join("odd.mp4"),
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=214x122:rate=25:duration=6",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=6",
            "-vf",
            "format=yuv444p,crop=213:121:0:0",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv444p",
            "-c:a",
            "aac",
        ],
    );
    let info = probe(ffprobe(), &input, &mut activity::discard).unwrap();
    assert_eq!((info.width, info.height), (213, 121));
    for (text, mode, fades, between) in [
        ("1-3", OutputMode::Separate, true, false),
        ("0.5-2.5\n3-5", OutputMode::Joined, true, true),
        ("", OutputMode::Separate, true, false),
    ] {
        let out = t.0.join(format!("o{}", text.len()));
        std::fs::create_dir_all(&out).unwrap();
        let p = plan(text, mode, fades, fades, between, 0.5, &info);
        let jobs = build(&input, &out, "odd", &p, &info);
        let o = &run_all(&jobs)[0];
        assert_eq!((o.width, o.height), (214, 122), "{text:?}");
        // The added column repeats its neighbour (not a black line).
        let edge = Command::new(ffmpeg())
            .args(["-v", "error", "-nostdin", "-i"])
            .arg(&jobs[0].output)
            .args(["-vf", "select=eq(n\\,20),format=gray,crop=1:ih/2:iw-1:0"])
            .args(["-frames:v", "1", "-f", "rawvideo", "pipe:1"])
            .output()
            .unwrap()
            .stdout;
        let mean = edge.iter().map(|&b| f64::from(b)).sum::<f64>() / edge.len() as f64;
        assert!(mean > 40.0, "{text:?}: right edge is black ({mean})");
    }
}

/// QA: anamorphic video (4:3 pixels, 16:9 picture) came out squeezed (SAR reset to 1:1).
#[test]
fn anamorphic_keeps_display_aspect() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("anam");
    let input = make_raw(
        &t.0.join("anam.mp4"),
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=240x180:rate=25:duration=6",
            "-vf",
            "setsar=4/3",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
        ],
    );
    let info = probe(ffprobe(), &input, &mut activity::discard).unwrap();
    assert_eq!(info.sar, (4, 3));
    for (text, mode) in [
        ("1-3", OutputMode::Separate),
        ("0.5-2.5\n3-5", OutputMode::Joined),
    ] {
        let out = t.0.join(format!("o{}", text.len()));
        std::fs::create_dir_all(&out).unwrap();
        let p = plan(text, mode, true, true, true, 0.5, &info);
        let jobs = build(&input, &out, "anam", &p, &info);
        run_all(&jobs);
        let f = &jobs[0].output;
        assert_eq!(vprop(f, "sample_aspect_ratio"), "4:3", "{text:?}");
        assert_eq!(vprop(f, "display_aspect_ratio"), "16:9", "{text:?}");
    }
}

/// QA: full-range (yuvj420p) input did not fade to black in separate/whole-video modes (last
/// frame RGB 16,16,16). It is converted to limited range in every mode.
#[test]
fn full_range_fades_to_black() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("full");
    let input = make_raw(
        &t.0.join("full.mp4"),
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=white:size=160x90:rate=25:duration=6",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuvj420p",
        ],
    );
    let info = probe(ffprobe(), &input, &mut activity::discard).unwrap();
    assert!(info.full_range);
    for (text, mode) in [
        ("1-3", OutputMode::Separate),
        ("", OutputMode::Separate),
        ("0.5-2.5\n3-5", OutputMode::Joined),
    ] {
        let out = t.0.join(format!("o{}", text.len()));
        std::fs::create_dir_all(&out).unwrap();
        let p = plan(text, mode, true, true, true, 0.5, &info);
        let jobs = build(&input, &out, "full", &p, &info);
        run_all(&jobs);
        let f = &jobs[0].output;
        assert_ne!(vprop(f, "color_range"), "pc", "{text:?}");
        let (_, frames, _) = streams(f);
        let rgb = last_rgb(f, frames);
        assert!(rgb.iter().all(|&c| c < 2.0), "{text:?}: last frame {rgb:?}");
        // The middle is still white (not crushed or dimmed).
        let mid = last_rgb(f, frames / 2);
        assert!(mid.iter().all(|&c| c > 250.0), "{text:?}: middle {mid:?}");
    }
}

/// QA: 50 ranges with dissolves came out about 1 s short at 25 fps. The joined length is now
/// the exact length within a frame, and video and audio agree.
#[test]
fn joined_length_exact_at_25_fps() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("exact");
    let input = make_raw(
        &t.0.join("in25.mp4"),
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=64x36:rate=25:duration=12",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=12",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ],
    );
    let info = probe(ffprobe(), &input, &mut activity::discard).unwrap();
    // 20 clips of 1.2 s with 0.5 s dissolves (12.5 frames each): 24 - 19 x 0.5 = 14.5 s.
    let text: String = (0..20)
        .map(|k| format!("{}-{}.2\n", k % 10, k % 10 + 1))
        .collect();
    let p = plan(&text, OutputMode::Joined, false, false, true, 0.5, &info);
    let jobs = build(&input, &t.0, "exact", &p, &info);
    // Intermediates no later step needs are gone by the final pass.
    let work = jobs[0].work.clone().unwrap();
    let final_share = 0.97;
    let mut checked = false;
    let cancel = Arc::new(AtomicBool::new(false));
    run_ffmpeg(
        ffmpeg(),
        &jobs[0],
        &cancel,
        &mut |p, _| {
            if p > final_share && !checked && work.exists() {
                let names = listing(&work);
                assert!(
                    !names
                        .iter()
                        .any(|n| n.contains("-head") || n.contains("-tail")),
                    "{names:?}"
                );
                checked = true;
            }
        },
        &mut activity::discard,
    )
    .unwrap();
    let (vd, frames, ad) = streams(&jobs[0].output);
    // round(14.5 * 25) = 363 (old: 20 x 30 - 19 x 13 = 353 frames, 0.4 s short).
    assert_eq!(frames, 363);
    assert!((vd - 14.52).abs() < 0.021, "{vd}");
    assert!((ad.unwrap() - 14.52).abs() < 0.03, "{ad:?}");
}

/// QA blocker: on detailed 1080p video a 0.5 s CRF 10 tail is larger than ffmpeg's default
/// probe size, its frame rate was misread (60 instead of 30 fps), and `xfade` refused to mix
/// it with a head read correctly. Noise next to plain test pattern gives exactly that pair: a
/// big tail and a small head, then the reverse (noise only there, to keep the test fast).
#[test]
fn dissolves_on_detailed_1080p() {
    if !tools_available() {
        return;
    }
    let t = TempDir::new("grain");
    let input = make_raw(
        &t.0.join("grain.mp4"),
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1920x1080:rate=30:duration=3.3,\
             noise=alls=40:allf=t+u:enable='between(t,0.6,1.1)+between(t,2.2,2.7)'",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=3.3",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-crf",
            "12",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ],
    );
    let info = probe(ffprobe(), &input, &mut activity::discard).unwrap();
    let p = plan(
        "0-1.1\n1.1-2.2\n2.2-3.3",
        OutputMode::Joined,
        true,
        true,
        true,
        0.5,
        &info,
    );
    let jobs = build(&input, &t.0, "grain", &p, &info);
    run_all(&jobs);
    // 3 x 1.1 s - 2 x 0.5 s.
    let (vd, frames, ad) = streams(&jobs[0].output);
    assert_eq!(frames, 69);
    assert!((vd - 2.3).abs() < 0.021, "{vd}");
    assert!((ad.unwrap() - 2.3).abs() < 0.03, "{ad:?}");
}
