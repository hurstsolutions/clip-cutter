//! Running ffprobe and ffmpeg: no shell, bounded output, cancellable.
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::{CoreError, FfmpegJob, MediaInfo};

const PROBE_STDOUT_CAP: u64 = 1024 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const STDERR_CAP: usize = 64 * 1024;
const POLL: Duration = Duration::from_millis(100);
/// Max characters of ffmpeg's stderr put in an error message.
const ERROR_MSG_CHARS: usize = 1500;

fn command(program: &Path) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

/// Read up to `cap` bytes (plus one, to detect overflow), then drain the rest so the child
/// never blocks on a full pipe.
fn read_capped(mut r: impl Read, cap: u64) -> (Vec<u8>, bool) {
    let mut buf = Vec::new();
    let _ = r.by_ref().take(cap + 1).read_to_end(&mut buf);
    let over = buf.len() as u64 > cap;
    if over {
        buf.truncate(cap as usize);
        let _ = std::io::copy(&mut r, &mut std::io::sink());
    }
    (buf, over)
}

/// Keep the last `cap` bytes of a stream.
fn read_tail(mut r: impl Read, cap: usize) -> Vec<u8> {
    let mut ring: VecDeque<u8> = VecDeque::with_capacity(cap.min(8192));
    let mut chunk = [0u8; 8192];
    loop {
        match r.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                ring.extend(&chunk[..n]);
                let excess = ring.len().saturating_sub(cap);
                ring.drain(..excess);
            }
        }
    }
    ring.into()
}

/// Last part of stderr, as a readable message.
fn stderr_message(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let text = text.trim();
    let n = text.chars().count();
    if n <= ERROR_MSG_CHARS {
        text.to_string()
    } else {
        let tail: String = text.chars().skip(n - ERROR_MSG_CHARS).collect();
        format!("...{tail}")
    }
}

fn kill_and_wait(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Wait for the child, polling every 100 ms. `stop` returns true to kill it.
fn wait_with(
    child: &mut Child,
    mut tick: impl FnMut() -> bool,
) -> std::io::Result<Option<ExitStatus>> {
    loop {
        if let Some(st) = child.try_wait()? {
            return Ok(Some(st));
        }
        if tick() {
            kill_and_wait(child);
            return Ok(None);
        }
    }
}

pub fn probe(ffprobe: &Path, input: &Path) -> Result<MediaInfo, CoreError> {
    let input = std::path::absolute(input).map_err(|e| CoreError::Probe(e.to_string()))?;
    let mut child = command(ffprobe)
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_streams",
            "-show_format",
        ])
        .arg("-i")
        .arg(&input)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| CoreError::Probe(format!("could not start ffprobe: {e}")))?;
    let stdout = child.stdout.take().expect("piped");
    let stderr = child.stderr.take().expect("piped");
    let out_t = std::thread::spawn(move || read_capped(stdout, PROBE_STDOUT_CAP));
    let err_t = std::thread::spawn(move || read_tail(stderr, STDERR_CAP));
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let status = wait_with(&mut child, || {
        std::thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
        Instant::now() >= deadline
    });
    let (out, over) = out_t.join().unwrap_or_default();
    let err = err_t.join().unwrap_or_default();
    let status = status.map_err(|e| CoreError::Probe(e.to_string()))?;
    let Some(status) = status else {
        return Err(CoreError::Probe("timed out after 30 s".into()));
    };
    if !status.success() {
        let msg = stderr_message(&err);
        return Err(CoreError::Probe(if msg.is_empty() {
            status.to_string()
        } else {
            msg
        }));
    }
    if over {
        return Err(CoreError::Probe("output too large".into()));
    }
    parse_probe_json(&out)
}

fn parse_rate(s: &str) -> Option<(u32, u32)> {
    let (n, d) = s.split_once('/').unwrap_or((s, "1"));
    let (n, d): (u32, u32) = (n.trim().parse().ok()?, d.trim().parse().ok()?);
    (n > 0 && d > 0).then_some((n, d))
}

/// Highest variable-frame-rate output rate.
const VFR_CAP: (u32, u32) = (60, 1);

fn rate_f(r: (u32, u32)) -> f64 {
    f64::from(r.0) / f64::from(r.1)
}

/// The constant output rate. Constant-rate input: its rate. Variable rate (`avg_frame_rate`
/// differs from `r_frame_rate`): `r_frame_rate`, the base rate all timestamps fit, capped at
/// 60 so a fine timestamp grid does not become a huge frame rate. Only 1 to 240 fps is used.
fn choose_rate(r: Option<(u32, u32)>, avg: Option<(u32, u32)>) -> Option<(u32, u32)> {
    let pick = match r {
        Some(r) if avg == Some(r) || rate_f(r) <= rate_f(VFR_CAP) => r,
        Some(_) => VFR_CAP,
        None => avg?,
    };
    crate::plan::valid_rate(pick)
}

fn parse_secs(v: Option<&serde_json::Value>) -> Option<Duration> {
    let s: f64 = v?.as_str()?.trim().parse().ok()?;
    (s.is_finite() && s > 0.0 && s < 1e9).then(|| Duration::from_secs_f64(s))
}

pub(crate) fn parse_probe_json(bytes: &[u8]) -> Result<MediaInfo, CoreError> {
    let v: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|e| CoreError::Probe(format!("bad ffprobe output: {e}")))?;
    let empty = Vec::new();
    let streams = v
        .get("streams")
        .and_then(|s| s.as_array())
        .unwrap_or(&empty);
    let kind =
        |s: &serde_json::Value, k: &str| s.get("codec_type").and_then(|t| t.as_str()) == Some(k);
    let is_cover = |s: &serde_json::Value| {
        s.get("disposition")
            .and_then(|d| d.get("attached_pic"))
            .and_then(|a| a.as_i64())
            == Some(1)
    };
    let video = streams
        .iter()
        .find(|s| kind(s, "video") && !is_cover(s))
        .ok_or_else(|| CoreError::Probe("no video stream".into()))?;
    let has_audio = streams.iter().any(|s| kind(s, "audio"));
    let dim = |k: &str| {
        video
            .get(k)
            .and_then(|x| x.as_u64())
            .and_then(|x| u32::try_from(x).ok())
            .unwrap_or(0)
    };
    let rate = |k: &str| video.get(k).and_then(|x| x.as_str()).and_then(parse_rate);
    let fps = choose_rate(rate("r_frame_rate"), rate("avg_frame_rate")).unwrap_or((0, 1));
    // Rotated video (phone clips) is decoded upright: report the displayed size.
    let rotation = video
        .get("side_data_list")
        .and_then(|l| l.as_array())
        .into_iter()
        .flatten()
        .find_map(|d| d.get("rotation").and_then(|r| r.as_i64()))
        .unwrap_or(0);
    let (mut width, mut height) = (dim("width"), dim("height"));
    if rotation.rem_euclid(180) == 90 {
        std::mem::swap(&mut width, &mut height);
    }
    let duration = parse_secs(v.get("format").and_then(|f| f.get("duration")))
        .or_else(|| parse_secs(video.get("duration")))
        .ok_or_else(|| CoreError::Probe("unknown duration".into()))?;
    Ok(MediaInfo {
        duration,
        has_audio,
        width,
        height,
        fps,
    })
}

enum Progress {
    /// Output time in microseconds.
    Time(u64),
}

/// Run ffmpeg once with `args`, reporting 0.0..=1.0 of `expected`. Kills ffmpeg on cancel.
/// Creates and removes no files itself.
fn run_pass(
    ffmpeg: &Path,
    args: &[OsString],
    expected: Duration,
    cancel: &Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(f32),
) -> Result<(), CoreError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(CoreError::Cancelled);
    }
    let mut child = command(ffmpeg)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| CoreError::Ffmpeg(format!("could not start ffmpeg: {e}")))?;
    let stdout = child.stdout.take().expect("piped");
    let stderr = child.stderr.take().expect("piped");
    let (tx, rx) = mpsc::channel();
    let out_t: JoinHandle<()> = std::thread::spawn(move || {
        for line in BufReader::new(stdout).split(b'\n') {
            let Ok(line) = line else { break };
            let line = String::from_utf8_lossy(&line);
            let line = line.trim();
            // Both keys carry microseconds (out_time_ms is misnamed in ffmpeg).
            let val = line
                .strip_prefix("out_time_us=")
                .or_else(|| line.strip_prefix("out_time_ms="));
            if let Some(us) = val.and_then(|v| v.parse::<u64>().ok()) {
                if tx.send(Progress::Time(us)).is_err() {
                    break;
                }
            }
        }
    });
    let err_t = std::thread::spawn(move || read_tail(stderr, STDERR_CAP));

    let total_us = expected.as_micros().max(1) as f64;
    let mut report = |us: u64| on_progress(((us as f64 / total_us) as f32).clamp(0.0, 1.0));
    let mut cancelled = false;
    let status = wait_with(&mut child, || {
        match rx.recv_timeout(POLL) {
            Ok(Progress::Time(us)) => {
                report(us);
                while let Ok(Progress::Time(us)) = rx.try_recv() {
                    report(us);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            // Stdout closed (process exiting): avoid a busy loop.
            Err(mpsc::RecvTimeoutError::Disconnected) => std::thread::sleep(POLL / 4),
        }
        cancelled = cancel.load(Ordering::SeqCst);
        cancelled
    });
    let _ = out_t.join();
    let err = err_t.join().unwrap_or_default();
    let status = match status {
        Err(e) => {
            kill_and_wait(&mut child);
            return Err(CoreError::Ffmpeg(e.to_string()));
        }
        Ok(None) => {
            return Err(if cancelled {
                CoreError::Cancelled
            } else {
                CoreError::Ffmpeg("stopped".into())
            });
        }
        Ok(Some(st)) => st,
    };
    if !status.success() {
        let msg = stderr_message(&err);
        return Err(CoreError::Ffmpeg(if msg.is_empty() {
            status.to_string()
        } else {
            msg
        }));
    }
    if cancel.load(Ordering::SeqCst) {
        // Finished at the same moment as the cancel: honour the cancel.
        return Err(CoreError::Cancelled);
    }
    Ok(())
}

/// The job's intermediate folder: created here (it must not exist), removed on drop.
struct WorkFolder(PathBuf);

impl WorkFolder {
    fn create(p: &Path) -> Result<Self, CoreError> {
        let mut b = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(p)
            .map_err(|e| CoreError::Ffmpeg(format!("Cannot create a temporary folder: {e}")))?;
        Ok(Self(p.to_path_buf()))
    }
}

impl Drop for WorkFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `dir/stem (n).ext`.
fn numbered(want: &Path, n: u32) -> PathBuf {
    if n <= 1 {
        return want.to_path_buf();
    }
    let stem = want.file_stem().unwrap_or_default().to_string_lossy();
    let name = match want.extension() {
        Some(ext) => format!("{stem} ({n}).{}", ext.to_string_lossy()),
        None => format!("{stem} ({n})"),
    };
    want.with_file_name(name)
}

/// Move the finished temp file to `want`, or to the next free " (n)" name, never replacing a
/// file: an atomic no-clobber rename or hard link where the file system has one, else reserve
/// the name with an exclusively created empty file and rename over that (our own) file.
fn publish(mut tmp: tempfile::TempPath, want: &Path) -> Result<PathBuf, CoreError> {
    let fail =
        |e: std::io::Error| CoreError::Ffmpeg(format!("Could not save the output file: {e}"));
    for n in 1..=10_000 {
        let cand = numbered(want, n);
        if std::fs::symlink_metadata(&cand).is_ok() {
            continue;
        }
        match tmp.persist_noclobber(&cand) {
            Ok(()) => return Ok(cand),
            Err(e) => {
                tmp = e.path;
                if e.error.kind() == std::io::ErrorKind::AlreadyExists {
                    continue;
                }
                // No hard links / no-replace rename here (FAT, some network drives).
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&cand)
                {
                    Ok(placeholder) => {
                        drop(placeholder);
                        return match std::fs::rename(&tmp, &cand) {
                            Ok(()) => {
                                let _ = tmp.keep();
                                Ok(cand)
                            }
                            Err(e) => {
                                let _ = std::fs::remove_file(&cand);
                                Err(fail(e))
                            }
                        };
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(fail(e)),
                }
            }
        }
    }
    Err(fail(std::io::Error::other("no free file name")))
}

/// Run one job: its intermediate passes, then the final pass. `on_progress` gets 0.0..=1.0,
/// never decreasing, across all passes. The final pass writes a hidden temp file created
/// exclusively in the output folder, which is moved into place without replacing anything;
/// returns the path written (`job.output`, or a " (n)" variant if that name was taken
/// meanwhile). On error or cancel, ffmpeg is killed and only files this call created (the
/// temp file and the intermediate folder) are removed.
pub fn run_ffmpeg(
    ffmpeg: &Path,
    job: &FfmpegJob,
    cancel: &Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(f32),
) -> Result<PathBuf, CoreError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(CoreError::Cancelled);
    }
    let out_dir = job
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| CoreError::Ffmpeg("bad output path".into()))?;
    let tmp = tempfile::Builder::new()
        .prefix(".ClipCutter-")
        .suffix(".part.mp4")
        .rand_bytes(12)
        .tempfile_in(out_dir)
        .map_err(|e| CoreError::Ffmpeg(format!("Can't write to the output folder: {e}")))?
        .into_temp_path();
    let _work = match &job.work {
        Some(w) => Some(WorkFolder::create(w)?),
        None => None,
    };
    for (path, text) in &job.files {
        std::fs::write(path, text)
            .map_err(|e| CoreError::Ffmpeg(format!("Cannot write a temporary file: {e}")))?;
    }

    let secs = |d: Duration| d.as_secs_f64().max(1e-3);
    let total: f64 = job
        .prepare
        .iter()
        .map(|s| secs(s.expected_duration))
        .sum::<f64>()
        + secs(job.expected_duration);
    let mut last = 0.0f32;
    let mut report = |p: f32| {
        if p > last {
            last = p;
            on_progress(p);
        }
    };
    let mut done = 0.0f64;
    for step in &job.prepare {
        let w = secs(step.expected_duration);
        run_pass(
            ffmpeg,
            &step.args,
            step.expected_duration,
            cancel,
            &mut |f| report(((done + f64::from(f) * w) / total) as f32),
        )?;
        done += w;
    }
    let mut args = job.args.clone();
    args.extend(["-f", "mp4", "-y"].map(OsString::from));
    args.push(tmp.as_os_str().to_os_string());
    let w = secs(job.expected_duration);
    run_pass(ffmpeg, &args, job.expected_duration, cancel, &mut |f| {
        report(((done + f64::from(f) * w) / total).min(0.999) as f32)
    })?;
    let path = publish(tmp, &job.output)?;
    report(1.0);
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates() {
        assert_eq!(parse_rate("30/1"), Some((30, 1)));
        assert_eq!(parse_rate("30000/1001"), Some((30000, 1001)));
        assert_eq!(parse_rate("25"), Some((25, 1)));
        assert_eq!(parse_rate("0/0"), None);
        assert_eq!(parse_rate("x"), None);
    }

    #[test]
    fn probe_json() {
        let j = br#"{"streams":[
            {"codec_type":"video","width":1920,"height":1080,"avg_frame_rate":"30000/1001","r_frame_rate":"30000/1001","disposition":{"attached_pic":0}},
            {"codec_type":"audio","sample_rate":"48000"}],
            "format":{"duration":"212.345000"}}"#;
        let i = parse_probe_json(j).unwrap();
        assert_eq!(i.width, 1920);
        assert_eq!(i.height, 1080);
        assert_eq!(i.fps, (30000, 1001));
        assert!(i.has_audio);
        assert_eq!(i.duration.as_millis(), 212_345);
    }

    #[test]
    fn probe_json_cover_art_and_fallbacks() {
        let j = br#"{"streams":[
            {"codec_type":"video","width":600,"height":600,"disposition":{"attached_pic":1}},
            {"codec_type":"video","width":640,"height":360,"avg_frame_rate":"0/0","r_frame_rate":"25/1","duration":"10.0"}],
            "format":{}}"#;
        let i = parse_probe_json(j).unwrap();
        assert_eq!((i.width, i.height, i.fps), (640, 360, (25, 1)));
        assert!(!i.has_audio);
        assert_eq!(i.duration, Duration::from_secs(10));
    }

    #[test]
    fn frame_rate_choice_vfr_and_bounds() {
        let c = |r, a| choose_rate(parse_rate(r), parse_rate(a));
        // CFR: unchanged.
        assert_eq!(c("30000/1001", "30000/1001"), Some((30000, 1001)));
        assert_eq!(c("120/1", "120/1"), Some((120, 1)));
        // QA #7 VFR: base rate, not the average.
        assert_eq!(c("30/1", "4500/199"), Some((30, 1)));
        // Fine timestamp grid (e.g. 1000/1 in WebM): capped at 60.
        assert_eq!(c("1000/1", "2997/100"), Some((60, 1)));
        assert_eq!(c("90000/1", "0/0"), Some((60, 1)));
        // Only r or only avg.
        assert_eq!(c("0/0", "25/1"), Some((25, 1)));
        assert_eq!(c("24/1", "0/0"), Some((24, 1)));
        // Out of 1..=240 (security L5): unknown, so no fps filter.
        assert_eq!(c("1000/1", "1000/1"), None);
        assert_eq!(c("1/2", "1/2"), None);
        assert_eq!(c("0/0", "0/0"), None);
        let j = br#"{"streams":[{"codec_type":"video","width":640,"height":360,
            "r_frame_rate":"30/1","avg_frame_rate":"4500/199"}],"format":{"duration":"20"}}"#;
        assert_eq!(parse_probe_json(j).unwrap().fps, (30, 1));
        let j = br#"{"streams":[{"codec_type":"video","width":640,"height":360,
            "r_frame_rate":"4000000000/1","avg_frame_rate":"4000000000/1"}],"format":{"duration":"20"}}"#;
        assert_eq!(parse_probe_json(j).unwrap().fps, (0, 1));
    }

    #[test]
    fn rotated_video_reports_display_size() {
        let j = br#"{"streams":[{"codec_type":"video","width":1920,"height":1080,
            "r_frame_rate":"30/1","side_data_list":[{"side_data_type":"Display Matrix","rotation":-90}]}],
            "format":{"duration":"5"}}"#;
        let i = parse_probe_json(j).unwrap();
        assert_eq!((i.width, i.height), (1080, 1920));
        let j = br#"{"streams":[{"codec_type":"video","width":1920,"height":1080,
            "r_frame_rate":"30/1","side_data_list":[{"rotation":180}]}],"format":{"duration":"5"}}"#;
        let i = parse_probe_json(j).unwrap();
        assert_eq!((i.width, i.height), (1920, 1080));
    }

    #[test]
    fn numbered_names() {
        let w = Path::new("/o/T - edit.mp4");
        assert_eq!(numbered(w, 1), PathBuf::from("/o/T - edit.mp4"));
        assert_eq!(numbered(w, 3), PathBuf::from("/o/T - edit (3).mp4"));
    }

    #[test]
    fn publish_never_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let want = dir.path().join("a.mp4");
        std::fs::write(&want, b"theirs").unwrap();
        std::fs::write(dir.path().join("a (2).mp4"), b"theirs 2").unwrap();
        let tmp = tempfile::Builder::new()
            .prefix(".ClipCutter-")
            .tempfile_in(dir.path())
            .unwrap();
        std::fs::write(tmp.path(), b"ours").unwrap();
        let tmp_path = tmp.path().to_path_buf();
        let got = publish(tmp.into_temp_path(), &want).unwrap();
        assert_eq!(got, dir.path().join("a (3).mp4"));
        assert_eq!(std::fs::read(&got).unwrap(), b"ours");
        assert_eq!(std::fs::read(&want).unwrap(), b"theirs");
        assert!(!tmp_path.exists(), "temp file left behind");
    }

    #[test]
    fn probe_json_errors() {
        assert!(parse_probe_json(b"not json").is_err());
        assert!(parse_probe_json(
            br#"{"streams":[{"codec_type":"audio"}],"format":{"duration":"1"}}"#
        )
        .unwrap_err()
        .to_string()
        .contains("no video"));
        assert!(parse_probe_json(
            br#"{"streams":[{"codec_type":"video"}],"format":{"duration":"N/A"}}"#
        )
        .unwrap_err()
        .to_string()
        .contains("unknown duration"));
    }

    #[test]
    fn capped_reads() {
        let data = vec![b'x'; 5000];
        let (b, over) = read_capped(&data[..], 4096);
        assert!(over);
        assert_eq!(b.len(), 4096);
        let (b, over) = read_capped(&data[..], 5000);
        assert!(!over);
        assert_eq!(b.len(), 5000);
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let tail = read_tail(&data[..], STDERR_CAP);
        assert_eq!(tail.len(), STDERR_CAP);
        assert_eq!(&tail[..], &data[data.len() - STDERR_CAP..]);
    }

    #[test]
    fn message_tail() {
        let long = "a".repeat(5000) + "END";
        let m = stderr_message(long.as_bytes());
        assert!(m.starts_with("...") && m.ends_with("END"));
        assert_eq!(stderr_message(b"  oops\n"), "oops");
    }
}
