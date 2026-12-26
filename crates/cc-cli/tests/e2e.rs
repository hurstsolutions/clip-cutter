//! End-to-end: cc-cli (the app's job runner + real pipeline) with real ffmpeg/ffprobe and a
//! fake yt-dlp that "downloads" a local test video. Skips when ffmpeg/ffprobe are missing.
//!
//! Tools: `CC_FFMPEG` / `CC_FFPROBE`, else the sidecars in app/src-tauri/binaries for the
//! host triple (`node scripts/fetch-sidecars.mjs`), else `ffmpeg` / `ffprobe` on PATH.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const URL: &str = "https://www.youtube.com/watch?v=AAAAAAAAAAA";
const TITLE: &str = "E2E: test/video";
const STEM: &str = "E2E test video";

fn host_triple() -> Option<&'static str> {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("x86_64", "linux") => Some("x86_64-unknown-linux-gnu"),
        ("x86_64", "macos") => Some("x86_64-apple-darwin"),
        ("aarch64", "macos") => Some("aarch64-apple-darwin"),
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
    // On PATH: as an absolute path (cc-cli resolves relative paths against its folder).
    let on_path = std::env::var_os("PATH").and_then(|p| {
        std::env::split_paths(&p)
            .map(|d| d.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
            .find(|f| f.is_file())
    });
    let candidates = [
        std::env::var_os(env).map(PathBuf::from),
        host_triple().map(|t| root.join(format!("app/src-tauri/binaries/{name}-{t}"))),
        // Linux names them clipcutter-ffmpeg etc. (tauri.linux.conf.json).
        host_triple().map(|t| root.join(format!("app/src-tauri/binaries/clipcutter-{name}-{t}"))),
        on_path,
    ];
    candidates.into_iter().flatten().find(|p| runs(p))
}

struct Env {
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
    dir: tempfile::TempDir,
    src: PathBuf,
}

fn setup() -> Option<Env> {
    setup_with(false)
}

/// `busy`: a 30 s 1280x720 testsrc2 video instead, which takes seconds to re-encode.
fn setup_with(busy: bool) -> Option<Env> {
    let (Some(ffmpeg), Some(ffprobe)) =
        (tool("ffmpeg", "CC_FFMPEG"), tool("ffprobe", "CC_FFPROBE"))
    else {
        eprintln!("skipping: ffmpeg/ffprobe not found");
        return None;
    };
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mp4");
    let mut cmd = Command::new(&ffmpeg);
    cmd.args(["-v", "error", "-nostdin"]);
    if busy {
        cmd.args(["-f", "lavfi", "-i", "testsrc2=s=1280x720:r=30:d=30"])
            .args([
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:d=30",
            ])
            .args(["-map", "0:v", "-map", "1:a", "-t", "30"]);
    } else {
        // 20 s: black for 10 s, then white for 10 s, 640x360 30 fps, with a sine tone.
        cmd.args(["-f", "lavfi", "-i", "color=c=black:s=640x360:r=30:d=10"])
            .args(["-f", "lavfi", "-i", "color=c=white:s=640x360:r=30:d=10"])
            .args([
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:d=20",
            ])
            .args(["-filter_complex", "[0:v][1:v]concat=n=2:v=1:a=0[v]"])
            .args(["-map", "[v]", "-map", "2:a", "-t", "20"]);
    }
    let st = cmd
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
        ])
        .args(["-c:a", "aac"])
        .arg(&src)
        .status()
        .unwrap();
    assert!(st.success(), "making the test video failed");
    Some(Env {
        ffmpeg,
        ffprobe,
        dir,
        src,
    })
}

impl Env {
    fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }

    /// Run cc-cli; work folders go under `<tmp>/temp`, outputs under `<tmp>/<out>`.
    fn cli(&self, out: &str, args: &[&str]) -> Output {
        self.cli_env(out, args, &[])
    }

    /// [`Env::cli`] with extra environment variables for the fake yt-dlp.
    fn cli_env(&self, out: &str, args: &[&str], vars: &[(&str, &str)]) -> Output {
        let temp = self.path("temp");
        let calls = self.path("calls.txt");
        std::fs::create_dir_all(&temp).unwrap();
        let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-yt-dlp.sh");
        let o = Command::new(env!("CARGO_BIN_EXE_cc-cli"))
            .env("FAKE_SRC", &self.src)
            .env("FAKE_TITLE", TITLE)
            .env("FAKE_CALLS", &calls)
            .envs(vars.iter().copied())
            .args(["--url", URL, "--ytdlp"])
            .arg(fake)
            .arg("--ffmpeg")
            .arg(&self.ffmpeg)
            .arg("--ffprobe")
            .arg(&self.ffprobe)
            .arg("--temp")
            .arg(&temp)
            .arg("--out")
            .arg(self.path(out))
            .args(args)
            .output()
            .unwrap();
        let empty: Vec<_> = std::fs::read_dir(&temp).unwrap().collect();
        assert!(empty.is_empty(), "work folder left behind: {empty:?}");
        o
    }

    fn outputs(&self, out: &str) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.path(out))
            .map(|d| {
                d.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    /// (duration secs, video frame count)
    fn probe(&self, f: &Path) -> (f64, u64) {
        let o = Command::new(&self.ffprobe)
            .args(["-v", "error", "-select_streams", "v:0", "-count_packets"])
            .args(["-show_entries", "format=duration:stream=nb_read_packets"])
            .args(["-of", "default=nw=1:nk=1"])
            .arg(f)
            .output()
            .unwrap();
        let s = String::from_utf8_lossy(&o.stdout);
        let mut it = s.split_whitespace();
        let frames = it.next().unwrap().parse().unwrap();
        let dur = it.next().unwrap().parse().unwrap();
        (dur, frames)
    }

    /// Mean luma (0..255) of video frame `n`.
    fn luma(&self, f: &Path, n: u32) -> f64 {
        let o = Command::new(&self.ffmpeg)
            .args(["-v", "error", "-nostdin", "-i"])
            .arg(f)
            .args(["-vf", &format!("select=eq(n\\,{n}),format=gray")])
            .args(["-frames:v", "1", "-f", "rawvideo", "pipe:1"])
            .output()
            .unwrap();
        assert!(!o.stdout.is_empty(), "no frame {n}");
        o.stdout.iter().map(|&b| f64::from(b)).sum::<f64>() / o.stdout.len() as f64
    }
}

fn ok(o: &Output) -> String {
    let s = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(
        o.status.success(),
        "cc-cli failed: {s}{}",
        String::from_utf8_lossy(&o.stderr)
    );
    s
}

impl Env {
    /// The fake yt-dlp's runs so far ("info <id>", "download json <id>", ...).
    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.path("calls.txt"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }
}

#[test]
fn one_look_up_per_video() {
    let Some(e) = setup() else { return };
    // As the app: Load (the look-up), then the job; the job and its download reuse it.
    let o = e.cli("out", &["--ranges", "1-3", "--load-first"]);
    let s = ok(&o);
    let log = String::from_utf8_lossy(&o.stderr);
    assert_eq!(
        e.calls(),
        ["info AAAAAAAAAAA", "download json AAAAAAAAAAA"],
        "{s}{log}"
    );
    assert!(
        log.contains("Using the video info from when you loaded it (0 s ago)"),
        "{log}"
    );
    // Without Load: the job's own look-up, then the download from it.
    let o = e.cli("out2", &["--ranges", "1-3"]);
    ok(&o);
    assert_eq!(
        e.calls()[2..],
        ["info AAAAAAAAAAA", "download json AAAAAAAAAAA"]
    );
}

#[test]
fn joined_with_dissolves_and_fades() {
    let Some(e) = setup() else { return };
    // Out of order, `end`, white - black - white, 0.5 s dissolves, fade in/out.
    let o = e.cli(
        "out",
        &[
            "--ranges",
            "0:12 - 0:14\\n3-5\n18 - end",
            "--mode",
            "joined",
            "--between",
            "--fade-in",
            "--fade-out",
            "--dissolve",
            "0.5",
        ],
    );
    let log = ok(&o);
    assert!(log.contains("[process]") && log.contains("[done]"), "{log}");
    assert_eq!(e.outputs("out"), [format!("{STEM} - edit.mp4")]);
    let f = e.path("out").join(format!("{STEM} - edit.mp4"));
    // 3 x 2 s - 2 x 0.5 s
    let (dur, frames) = e.probe(&f);
    assert!((dur - 5.0).abs() < 0.05, "duration {dur}");
    assert_eq!(frames, 150);
    let y = |n| e.luma(&f, n);
    // format=gray gives full-range luma: black ~0, white ~255.
    let (black, white) = (0.0, 255.0);
    assert!(y(0) < black + 20.0, "fade in starts black: {}", y(0));
    assert!((y(30) - white).abs() < 10.0, "white clip: {}", y(30));
    // First dissolve runs 1.5..2.0 s; its middle (frame 52.5) is half white, half black.
    let mid = (y(52) + y(53)) / 2.0;
    assert!(
        (mid - (black + white) / 2.0).abs() < 25.0,
        "dissolve mid {mid}"
    );
    assert!((y(75) - black).abs() < 10.0, "black clip: {}", y(75));
    assert!((y(120) - white).abs() < 10.0, "last clip: {}", y(120));
    // QA #6: the fade out reaches black on the last frame.
    assert!(y(149) < black + 3.0, "fade out ends black: {}", y(149));
}

#[test]
fn separate_whole_and_name_collisions() {
    let Some(e) = setup() else { return };
    let args = [
        "--ranges",
        "18 - end\n0:01-0:02.5",
        "--fade-in",
        "--fade-out",
        // the clips are 1.5-2 s: shorter than two of the default 1 s fades
        "--dissolve",
        "0.5",
    ];
    ok(&e.cli("out", &args));
    ok(&e.cli("out", &args));
    ok(&e.cli("out", &[]));
    assert_eq!(
        e.outputs("out"),
        [
            format!("{STEM} - clip 01 (2).mp4"),
            format!("{STEM} - clip 01.mp4"),
            format!("{STEM} - clip 02 (2).mp4"),
            format!("{STEM} - clip 02.mp4"),
            format!("{STEM}.mp4"),
        ]
    );
    let dur = |n: &str| e.probe(&e.path("out").join(n)).0;
    assert!((dur(&format!("{STEM} - clip 01.mp4")) - 2.0).abs() < 0.05);
    assert!((dur(&format!("{STEM} - clip 02 (2).mp4")) - 1.5).abs() < 0.05);
    assert!((dur(&format!("{STEM}.mp4")) - 20.0).abs() < 0.05);
}

#[test]
fn cancel_while_processing_leaves_nothing() {
    let Some(e) = setup_with(true) else { return };
    // One joined job; cancel once ffmpeg has reported some progress.
    let o = e.cli(
        "out",
        &[
            "--ranges",
            "1-29\n0-5",
            "--mode",
            "joined",
            "--between",
            "--cancel-at",
            "process:55",
        ],
    );
    let log = String::from_utf8_lossy(&o.stdout);
    assert_eq!(o.status.code(), Some(3), "{log}");
    assert!(
        log.contains("cancel requested") && log.contains("[cancelled]"),
        "{log}"
    );
    assert!(e.outputs("out").is_empty(), "{:?}", e.outputs("out"));
}

#[test]
fn bad_range_is_an_error_without_output() {
    let Some(e) = setup() else { return };
    let o = e.cli("out", &["--ranges", "0:15 - 0:25"]);
    let log = String::from_utf8_lossy(&o.stdout);
    assert_eq!(o.status.code(), Some(1), "{log}");
    assert!(log.contains("after the end of the video"), "{log}");
    assert!(e.outputs("out").is_empty());
}

#[test]
fn relaxed_grammar_and_end_clamped_to_real_duration() {
    let Some(e) = setup() else { return };
    // U+2212 minus as separator, ".5" and "0:2." forms, single-digit fields, and an end 0.4 s
    // past the real 20 s (YouTube's rounded duration): clamped, not an error.
    let o = e.cli(
        "out",
        &["--ranges", "0:0:18 \u{2212} 20.4\n.5 - 0:2.", "--fade-out"],
    );
    let log = ok(&o);
    assert!(log.contains("[done]"), "{log}");
    let f1 = e.path("out").join(format!("{STEM} - clip 01.mp4"));
    let f2 = e.path("out").join(format!("{STEM} - clip 02.mp4"));
    let (d1, n1) = e.probe(&f1);
    let (d2, n2) = e.probe(&f2);
    assert!((d1 - 2.0).abs() < 0.05 && n1 == 60, "{d1} {n1}");
    assert!((d2 - 1.5).abs() < 0.05 && n2 == 45, "{d2} {n2}");
    assert!(e.luma(&f1, 59) < 3.0);
    // More than 0.5 s past the end is still an error.
    let o = e.cli("out2", &["--ranges", "18 - 20.6"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(e.outputs("out2").is_empty());
}

#[test]
fn joined_many_ranges_with_dissolves() {
    let Some(e) = setup() else { return };
    // 20 ranges: the multi-pass joiner keeps exact length and leaves no temp files.
    let ranges: String = (0..20)
        .map(|k| format!("{}-{}\\n", k % 18, k % 18 + 2))
        .collect();
    let o = e.cli(
        "out",
        &[
            "--ranges",
            &ranges,
            "--mode",
            "joined",
            "--between",
            "--fade-in",
            "--fade-out",
            "--dissolve",
            "0.4",
        ],
    );
    let log = ok(&o);
    let mut last = 0.0;
    for l in log.lines().filter(|l| l.starts_with("[process]")) {
        let pct: f64 = l[9..]
            .trim_start()
            .split('%')
            .next()
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(pct >= last, "progress went back: {l}");
        last = pct;
    }
    let f = e.path("out").join(format!("{STEM} - edit.mp4"));
    let (dur, frames) = e.probe(&f);
    // 20 x 2 s - 19 x 0.4 s = 32.4 s
    assert_eq!(frames, 20 * 60 - 19 * 12);
    assert!((dur - 32.4).abs() < 0.05, "{dur}");
    assert_eq!(e.outputs("out"), [format!("{STEM} - edit.mp4")]);
}

/// The fake reports the test video's real length (20 s), as YouTube would.
const LEN20: (&str, &str) = ("FAKE_DURATION", "20");

#[test]
fn sections_only_cuts_exactly_from_a_part_that_starts_between_keyframes() {
    let Some(e) = setup() else { return };
    // The test video has a keyframe only at 0 and every 8.3 s: the part 4.5-15.5 starts with a
    // pre-roll of 4.5 s, hidden by an edit list. The clip crosses black -> white at 10 s.
    let o = e.cli_env(
        "out",
        &["--ranges", "9.5 - 10.5", "--sections-only"],
        &[LEN20],
    );
    let s = ok(&o);
    let log = String::from_utf8_lossy(&o.stderr);
    assert_eq!(
        e.calls(),
        ["info AAAAAAAAAAA", "download json AAAAAAAAAAA sections 1"],
        "{s}{log}"
    );
    assert!(
        log.contains("Downloading only the selected part: 0:11 of 0:20"),
        "{log}"
    );
    assert!(s.contains("Downloading part 1 of 1"), "{s}");
    assert!(s.contains("Reading the downloaded parts"), "{s}");
    let f = e.path("out").join(format!("{STEM} - clip 01.mp4"));
    let (dur, frames) = e.probe(&f);
    assert!((dur - 1.0).abs() < 0.05 && frames == 30, "{dur} {frames}");
    // Exactly 15 black frames, then white: the clip starts at 9.5 s of the video, not at the
    // part's first keyframe.
    assert!(e.luma(&f, 14) < 20.0, "{}", e.luma(&f, 14));
    assert!(e.luma(&f, 15) > 235.0, "{}", e.luma(&f, 15));
}

#[test]
fn sections_only_joins_clips_from_two_parts_with_a_dissolve() {
    let Some(e) = setup() else { return };
    // Parts 0-7.5 (black) and 13.5-end (white, downloaded to the real end).
    let o = e.cli_env(
        "out",
        &[
            "--ranges",
            "1 - 2.5\\n18.5 - end",
            "--mode",
            "joined",
            "--between",
            "--fade-in",
            "--dissolve",
            "0.5",
            "--sections-only",
        ],
        &[LEN20],
    );
    let s = ok(&o);
    let log = String::from_utf8_lossy(&o.stderr);
    assert!(
        log.contains("Downloading only the selected parts (2)"),
        "{log}"
    );
    assert!(s.contains("Downloading part 2 of 2"), "{s}");
    assert_eq!(e.calls()[1], "download json AAAAAAAAAAA sections 2");
    let f = e.path("out").join(format!("{STEM} - edit.mp4"));
    // 1.5 s + 1.5 s - 0.5 s
    let (dur, frames) = e.probe(&f);
    assert!((dur - 2.5).abs() < 0.05 && frames == 75, "{dur} {frames}");
    assert!(e.luma(&f, 0) < 20.0);
    assert!(e.luma(&f, 25) < 20.0, "black clip");
    // The dissolve runs 1.0-1.5 s (frames 30-44): half way it is mid grey.
    let mid = (e.luma(&f, 37) + e.luma(&f, 38)) / 2.0;
    assert!((mid - 127.5).abs() < 25.0, "dissolve mid {mid}");
    assert!(e.luma(&f, 50) > 235.0, "white clip");
    // `end` is the real end of the stream: the last frame is still white.
    assert!(e.luma(&f, 74) > 235.0);
}

#[test]
fn sections_only_falls_back_to_the_whole_video() {
    let Some(e) = setup() else { return };
    let o = e.cli_env(
        "out",
        &["--ranges", "9.5 - 10.5", "--sections-only"],
        &[LEN20, ("FAKE_SECTIONS_FAIL", "1")],
    );
    let s = ok(&o);
    let log = String::from_utf8_lossy(&o.stderr);
    assert_eq!(
        e.calls(),
        [
            "info AAAAAAAAAAA",
            "download json AAAAAAAAAAA sections 1",
            "download json AAAAAAAAAAA"
        ],
        "{s}{log}"
    );
    assert!(
        log.contains("Downloading only the selected parts did not work")
            && log.contains("Downloading the whole video instead"),
        "{log}"
    );
    let f = e.path("out").join(format!("{STEM} - clip 01.mp4"));
    assert_eq!(e.probe(&f).1, 30);
    assert!(e.luma(&f, 14) < 20.0 && e.luma(&f, 15) > 235.0);
}
