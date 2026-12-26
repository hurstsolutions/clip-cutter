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

use crate::activity::{self, ActivityLine, Feed, Level, Sink, Source};
use crate::{CoreError, FfmpegJob, MediaInfo};

const PROBE_STDOUT_CAP: u64 = 1024 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const STDERR_CAP: usize = 64 * 1024;
const POLL: Duration = Duration::from_millis(100);
/// Max characters of ffmpeg's stderr put in an error message.
const ERROR_MSG_CHARS: usize = 1500;
/// Longest stderr line passed on to the activity log (it is cut to 500 characters there).
const ACTIVITY_LINE_BYTES: usize = 4096;

fn command(program: &Path) -> Command {
    let mut c = Command::new(program);
    crate::child::die_with_parent(&mut c);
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

/// Keep the last `cap` bytes of a stream (true if anything before them was dropped), and send every non-empty line (at most
/// [`ACTIVITY_LINE_BYTES`] of it) to `tx` as it arrives, for the activity log.
fn read_tail_lines(mut r: impl Read, cap: usize, tx: mpsc::Sender<Event>) -> (Vec<u8>, bool) {
    let mut ring: VecDeque<u8> = VecDeque::with_capacity(cap.min(8192));
    let mut chunk = [0u8; 8192];
    let mut dropped = false;
    let mut line: Vec<u8> = Vec::new();
    let send = |line: &mut Vec<u8>| {
        if !line.is_empty() {
            let _ = tx.send(Event::Stderr(String::from_utf8_lossy(line).into_owned()));
            line.clear();
        }
    };
    loop {
        match r.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                for &b in &chunk[..n] {
                    if b == b'\n' || b == b'\r' {
                        send(&mut line);
                    } else if line.len() < ACTIVITY_LINE_BYTES {
                        line.push(b);
                    }
                }
                ring.extend(&chunk[..n]);
                let excess = ring.len().saturating_sub(cap);
                dropped |= excess > 0;
                ring.drain(..excess);
            }
        }
    }
    send(&mut line);
    (ring.into(), dropped)
}

/// Cut one line to `max` characters, ending in "…" when cut.
fn cut_line(l: &str, max: usize) -> String {
    if l.chars().count() <= max {
        l.to_string()
    } else {
        let mut s: String = l.chars().take(max.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

/// ffmpeg's stderr as a readable message of whole lines, at most [`ERROR_MSG_CHARS`]: the
/// first line (with `-loglevel error` that is the cause, e.g. the encoder's complaint; if the
/// start was dropped, the first line that mentions an error), then as many of the last lines
/// as fit, with "…" for lines left out. `truncated`: the start of the stream was dropped, so
/// the first line is partial and is skipped.
fn stderr_message(raw: &[u8], truncated: bool) -> String {
    let text = String::from_utf8_lossy(raw);
    let mut lines: Vec<&str> = text
        .split(['\n', '\r'])
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if truncated && !lines.is_empty() {
        lines.remove(0);
    }
    let len = |ls: &[&str]| ls.iter().map(|l| l.chars().count() + 1).sum::<usize>();
    if len(&lines) <= ERROR_MSG_CHARS {
        return lines.join("\n");
    }
    let key = if truncated {
        lines
            .iter()
            .position(|l| l.to_ascii_lowercase().contains("error"))
            .unwrap_or(0)
    } else {
        0
    };
    let first = cut_line(lines[key], ERROR_MSG_CHARS / 2);
    let mut budget = ERROR_MSG_CHARS.saturating_sub(first.chars().count() + 3);
    let mut tail: Vec<&str> = Vec::new();
    for l in lines[key + 1..].iter().rev() {
        let c = l.chars().count() + 1;
        if c > budget {
            break;
        }
        budget -= c;
        tail.push(l);
    }
    tail.reverse();
    let mut out = first;
    if key + 1 + tail.len() < lines.len() {
        out.push_str("\n…");
    }
    for l in tail {
        out.push('\n');
        out.push_str(l);
    }
    out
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

/// Read duration, audio, size and frame rate of `input`. ffprobe's own lines (and how long it
/// took) go to `activity`.
pub fn probe(ffprobe: &Path, input: &Path, activity: Sink) -> Result<MediaInfo, CoreError> {
    let input = std::path::absolute(input).map_err(|e| CoreError::Probe(e.to_string()))?;
    let mut feed = Feed::new(activity);
    feed.app("Reading the downloaded video with ffprobe");
    let started = Instant::now();
    let mut child = crate::child::spawn(
        command(ffprobe)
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
            .stderr(Stdio::piped()),
    )
    .map_err(|e| CoreError::Probe(format!("could not start ffprobe: {e}")))?;
    let stdout = child.stdout.take().expect("piped");
    let stderr = child.stderr.take().expect("piped");
    let (tx, rx) = mpsc::channel();
    let out_t = std::thread::spawn(move || read_capped(stdout, PROBE_STDOUT_CAP));
    let err_t = std::thread::spawn(move || read_tail_lines(stderr, STDERR_CAP, tx));
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let forward = |feed: &mut Feed, e: Event| {
        if let Event::Stderr(l) = e {
            feed.push(ActivityLine::new(Level::Warn, Source::Ffprobe, l));
        }
    };
    let status = wait_with(&mut child, || {
        let wait = POLL.min(deadline.saturating_duration_since(Instant::now()));
        match rx.recv_timeout(wait) {
            Ok(e) => forward(&mut feed, e),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => std::thread::sleep(wait),
        }
        Instant::now() >= deadline
    });
    let (out, over) = out_t.join().unwrap_or_default();
    let (err, err_cut) = err_t.join().unwrap_or_default();
    while let Ok(e) = rx.try_recv() {
        forward(&mut feed, e);
    }
    let status = status.map_err(|e| CoreError::Probe(e.to_string()))?;
    let Some(status) = status else {
        // Keep what ffprobe said: the error text carries its last lines.
        let tail = activity::tail_lines(&String::from_utf8_lossy(&err), activity::TAIL_LINES);
        let mut msg = format!(
            "timed out after {} s while reading the downloaded video",
            PROBE_TIMEOUT.as_secs()
        );
        if !tail.is_empty() {
            msg.push('\n');
            msg.push_str(&tail);
        }
        return Err(CoreError::Probe(msg));
    };
    feed.app(format!(
        "ffprobe answered in {}",
        activity::elapsed_text(started.elapsed())
    ));
    if !status.success() {
        let msg = stderr_message(&err, err_cut);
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
    // "4:3"; "0:1" / "N/A" / absent mean unknown (square pixels).
    let mut sar = video
        .get("sample_aspect_ratio")
        .and_then(|x| x.as_str())
        .and_then(|s| s.split_once(':'))
        .and_then(|(n, d)| Some((n.trim().parse::<u32>().ok()?, d.trim().parse::<u32>().ok()?)))
        .filter(|&(n, d)| n > 0 && d > 0)
        .unwrap_or((1, 1));
    if rotation.rem_euclid(180) == 90 {
        std::mem::swap(&mut width, &mut height);
        sar = (sar.1, sar.0);
    }
    let text = |k: &str| video.get(k).and_then(|x| x.as_str()).unwrap_or("");
    let full_range = text("color_range") == "pc" || text("pix_fmt").starts_with("yuvj");
    let duration = parse_secs(v.get("format").and_then(|f| f.get("duration")))
        .or_else(|| parse_secs(video.get("duration")))
        .ok_or_else(|| CoreError::Probe("unknown duration".into()))?;
    // Negative (an edit list's pre-roll) or absent means zero.
    let start = parse_secs(v.get("format").and_then(|f| f.get("start_time"))).unwrap_or_default();
    Ok(MediaInfo {
        duration,
        has_audio,
        width,
        height,
        fps,
        sar,
        full_range,
        start,
    })
}

/// What the reader threads of a running ffmpeg / ffprobe send to the waiting thread.
enum Event {
    /// Output time in microseconds.
    Time(u64),
    /// One `frame=… time=… speed=…` summary per `-progress` block.
    Status(String),
    /// A line of stderr.
    Stderr(String),
}

/// `-progress` keys collected into a `frame=… time=… speed=…` line like ffmpeg's own stats.
#[derive(Default)]
struct StatusLine {
    frame: String,
    time: String,
    speed: String,
}

impl StatusLine {
    /// Feed one `key=value` line; returns the summary at the end of a block (`progress=`).
    fn feed(&mut self, line: &str) -> Option<String> {
        let (k, v) = line.split_once('=')?;
        let v = v.trim();
        match k.trim() {
            "frame" => self.frame = v.to_string(),
            "out_time" => {
                // 00:00:05.120000 -> 00:00:05.12
                self.time = match v.split_once('.') {
                    Some((a, b)) => format!("{a}.{}", &b[..b.len().min(2)]),
                    None => v.to_string(),
                };
            }
            "speed" => self.speed = v.to_string(),
            "progress" => {
                let mut parts = Vec::new();
                for (k, v) in [
                    ("frame", &self.frame),
                    ("time", &self.time),
                    ("speed", &self.speed),
                ] {
                    if !v.is_empty() && v != "N/A" {
                        parts.push(format!("{k}={v}"));
                    }
                }
                return (!parts.is_empty()).then(|| parts.join(" "));
            }
            _ => {}
        }
        None
    }
}

/// Run ffmpeg once with `args`, reporting 0.0..=1.0 of `expected`. Kills ffmpeg on cancel.
/// Creates and removes no files itself. Its stderr and a `frame=… time=…` line (at most one
/// every 2 s) go to `activity`.
fn run_pass(
    ffmpeg: &Path,
    args: &[OsString],
    expected: Duration,
    cancel: &Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(f32),
    activity: Sink,
) -> Result<(), CoreError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(CoreError::Cancelled);
    }
    let mut child = crate::child::spawn(
        command(ffmpeg)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )
    .map_err(|e| CoreError::Ffmpeg(format!("could not start ffmpeg: {e}")))?;
    let stdout = child.stdout.take().expect("piped");
    let stderr = child.stderr.take().expect("piped");
    let (tx, rx) = mpsc::channel();
    let err_tx = tx.clone();
    let out_t: JoinHandle<()> = std::thread::spawn(move || {
        let mut status = StatusLine::default();
        for line in BufReader::new(stdout).split(b'\n') {
            let Ok(line) = line else { break };
            let line = String::from_utf8_lossy(&line);
            let line = line.trim();
            // Both keys carry microseconds (out_time_ms is misnamed in ffmpeg).
            let val = line
                .strip_prefix("out_time_us=")
                .or_else(|| line.strip_prefix("out_time_ms="));
            let ev = if let Some(us) = val.and_then(|v| v.parse::<u64>().ok()) {
                Some(Event::Time(us))
            } else {
                status.feed(line).map(Event::Status)
            };
            if let Some(ev) = ev {
                if tx.send(ev).is_err() {
                    break;
                }
            }
        }
    });
    let err_t = std::thread::spawn(move || read_tail_lines(stderr, STDERR_CAP, err_tx));

    let mut feed = Feed::new(activity);
    let total_us = expected.as_micros().max(1) as f64;
    let mut handle = |feed: &mut Feed, e: Event| match e {
        Event::Time(us) => on_progress(((us as f64 / total_us) as f32).clamp(0.0, 1.0)),
        Event::Status(s) => feed.push(ActivityLine::progress(Source::Ffmpeg, s)),
        Event::Stderr(l) => feed.push(ActivityLine::new(Level::Warn, Source::Ffmpeg, l)),
    };
    let mut cancelled = false;
    let status = wait_with(&mut child, || {
        match rx.recv_timeout(POLL) {
            Ok(e) => {
                handle(&mut feed, e);
                while let Ok(e) = rx.try_recv() {
                    handle(&mut feed, e);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            // Both pipes closed (process exiting): avoid a busy loop.
            Err(mpsc::RecvTimeoutError::Disconnected) => std::thread::sleep(POLL / 4),
        }
        cancelled = cancel.load(Ordering::SeqCst);
        cancelled
    });
    let _ = out_t.join();
    let (err, err_cut) = err_t.join().unwrap_or_default();
    while let Ok(e) = rx.try_recv() {
        handle(&mut feed, e);
    }
    drop(feed);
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
        let msg = stderr_message(&err, err_cut);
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
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut b = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(p)
            .map_err(|e| CoreError::Io(format!("Cannot create a temporary folder: {e}")))?;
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
    let fail = |e: std::io::Error| CoreError::Io(format!("Could not save the output file: {e}"));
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

/// True if an error text says a drive is full (ffmpeg's strerror text or an OS error).
pub(crate) fn is_disk_full(msg: &str) -> bool {
    let l = msg.to_ascii_lowercase();
    [
        "no space left on device",
        "not enough space on the disk",
        "disk full",
        "disk quota exceeded",
        "os error 28)",
        "os error 112)",
    ]
    .iter()
    .any(|p| l.contains(p))
}

/// Which folder a failing write went to, for a "disk full" message that says where.
#[derive(Clone, Copy)]
enum Place<'a> {
    Temp(&'a Path),
    Output(&'a Path),
}

/// A disk-full failure becomes [`CoreError::DiskFull`] naming the folder; others pass through.
fn locate_disk_full(e: CoreError, place: Place) -> CoreError {
    let text = match &e {
        CoreError::Ffmpeg(m) | CoreError::Io(m) => m.as_str(),
        _ => return e,
    };
    if !is_disk_full(text) {
        return e;
    }
    CoreError::DiskFull(match place {
        Place::Temp(dir) => format!(
            "Not enough free disk space for the temporary files: the drive with the \
             temporary folder ({}) is full. Free up space on that drive and try again.",
            dir.display()
        ),
        Place::Output(dir) => format!(
            "Not enough free disk space in the output folder ({}): its drive is full. Free \
             up space there or choose an output folder on another drive, and try again.",
            dir.display()
        ),
    })
}

/// A fresh private (0700 on unix) hidden folder `.ClipCutter-<random>` in `dir`, removed
/// with everything in it on drop.
fn private_part_dir(dir: &Path) -> std::io::Result<tempfile::TempDir> {
    let mut b = tempfile::Builder::new();
    b.prefix(".ClipCutter-").rand_bytes(12);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        b.permissions(std::fs::Permissions::from_mode(0o700));
    }
    b.tempdir_in(dir)
}

/// Run one job: its intermediate passes, then the final pass. `on_progress` gets 0.0..=1.0,
/// never decreasing, across all passes. Intermediates a step lists in
/// [`FfmpegStep::remove_after`] are deleted as soon as that step succeeds. The final pass
/// writes `part.mp4` in a fresh private hidden folder it creates in the output folder (so
/// ffmpeg's `-y` can only ever overwrite our own file, never follow a link someone put in a
/// shared folder); the file is then moved into the output folder without replacing anything
/// and the folder removed. Returns the path written (`job.output`, or a " (n)" variant if
/// that name was taken meanwhile). On error or cancel, ffmpeg is killed and only files this
/// call created (the part folder and the intermediate folder) are removed. A full drive is
/// reported as [`CoreError::DiskFull`] naming the temporary or the output folder.
///
/// `on_progress` also gets the label of the step running ([`crate::FfmpegStep::label`], then
/// [`FfmpegJob::label`]); each step's start and ffmpeg's own output go to `activity`.
pub fn run_ffmpeg(
    ffmpeg: &Path,
    job: &FfmpegJob,
    cancel: &Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(f32, &str),
    activity: Sink,
) -> Result<PathBuf, CoreError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(CoreError::Cancelled);
    }
    let out_dir = job
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| CoreError::Io("Bad output path.".into()))?;
    let out_place = Place::Output(out_dir);
    let part_dir = private_part_dir(out_dir).map_err(|e| {
        locate_disk_full(
            CoreError::Io(format!("Can't write to the output folder: {e}")),
            out_place,
        )
    })?;
    // Dropped (file deleted) before part_dir is removed.
    let part_path = part_dir.path().join("part.mp4");
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part_path)
        .map_err(|e| {
            locate_disk_full(
                CoreError::Io(format!("Can't write to the output folder: {e}")),
                out_place,
            )
        })?;
    let part = tempfile::TempPath::try_from_path(part_path)
        .map_err(|e| CoreError::Io(format!("Bad output path: {e}")))?;
    let temp_dir = job
        .work
        .as_deref()
        .map(|w| w.parent().unwrap_or(w))
        .unwrap_or(out_dir);
    let temp_place = Place::Temp(temp_dir);
    let _work = match &job.work {
        Some(w) => Some(WorkFolder::create(w).map_err(|e| locate_disk_full(e, temp_place))?),
        None => None,
    };
    for (path, text) in &job.files {
        std::fs::write(path, text).map_err(|e| {
            locate_disk_full(
                CoreError::Io(format!("Cannot write a temporary file: {e}")),
                temp_place,
            )
        })?;
    }

    let secs = |d: Duration| d.as_secs_f64().max(1e-3);
    let total: f64 = job
        .prepare
        .iter()
        .map(|s| secs(s.expected_duration))
        .sum::<f64>()
        + secs(job.expected_duration);
    let mut last = 0.0f32;
    // `force`: report even without movement, when a new step starts.
    let mut report = |p: f32, label: &str, force: bool| {
        if p > last || force {
            last = last.max(p);
            on_progress(last, label);
        }
    };
    let passes = job.prepare.len() + 1;
    let start_pass = |k: usize, label: &str, activity: &mut dyn FnMut(ActivityLine)| {
        let text = if passes > 1 {
            format!("{label} (ffmpeg run {k} of {passes})")
        } else {
            format!("{label} (ffmpeg)")
        };
        activity(ActivityLine::app(text));
    };
    let mut done = 0.0f64;
    for (k, step) in job.prepare.iter().enumerate() {
        let w = secs(step.expected_duration);
        start_pass(k + 1, &step.label, activity);
        // Say which step runs even before ffmpeg reports its first progress.
        report(0.0, &step.label, true);
        run_pass(
            ffmpeg,
            &step.args,
            step.expected_duration,
            cancel,
            &mut |f| {
                report(
                    ((done + f64::from(f) * w) / total) as f32,
                    &step.label,
                    false,
                )
            },
            activity,
        )
        .map_err(|e| locate_disk_full(e, temp_place))?;
        for f in &step.remove_after {
            let _ = std::fs::remove_file(f);
        }
        done += w;
    }
    let mut args = job.args.clone();
    args.extend(["-f", "mp4", "-y"].map(OsString::from));
    args.push(part.as_os_str().to_os_string());
    let w = secs(job.expected_duration);
    start_pass(passes, &job.label, activity);
    report(0.0, &job.label, true);
    run_pass(
        ffmpeg,
        &args,
        job.expected_duration,
        cancel,
        &mut |f| {
            report(
                ((done + f64::from(f) * w) / total).min(0.999) as f32,
                &job.label,
                false,
            )
        },
        activity,
    )
    .map_err(|e| locate_disk_full(e, out_place))?;
    // Only ever publish a regular file (never a link that replaced ours).
    if !std::fs::symlink_metadata(&part).is_ok_and(|m| m.file_type().is_file()) {
        return Err(CoreError::Io(
            "Could not save the output file: the temporary file was replaced.".into(),
        ));
    }
    let path = publish(part, &job.output).map_err(|e| locate_disk_full(e, out_place))?;
    drop(part_dir);
    report(1.0, &job.label, false);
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
    fn progress_blocks_become_status_lines() {
        let mut s = StatusLine::default();
        let mut out = Vec::new();
        for l in [
            "frame=120",
            "fps=60.0",
            "out_time_us=5120000",
            "out_time=00:00:05.120000",
            "speed=2.04x",
            "progress=continue",
            "frame=240",
            "out_time=N/A",
            "speed=N/A",
            "progress=end",
        ] {
            out.extend(s.feed(l));
        }
        assert_eq!(out, ["frame=120 time=00:00:05.12 speed=2.04x", "frame=240"]);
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
        let (tx, rx) = mpsc::channel();
        let (tail, cut) = read_tail_lines(&data[..], STDERR_CAP, tx);
        assert!(cut);
        assert!(rx.try_iter().count() > 0);
        let (tx, rx) = mpsc::channel();
        let (all, cut) = read_tail_lines(&b"one\r\ntwo\n\nthree"[..], STDERR_CAP, tx);
        assert!(!cut && all.len() == 15);
        let lines: Vec<String> = rx
            .try_iter()
            .filter_map(|e| match e {
                Event::Stderr(l) => Some(l),
                _ => None,
            })
            .collect();
        assert_eq!(lines, ["one", "two", "three"]);
        assert_eq!(tail.len(), STDERR_CAP);
        assert_eq!(&tail[..], &data[data.len() - STDERR_CAP..]);
    }

    #[test]
    fn message_keeps_whole_lines() {
        assert_eq!(stderr_message(b"  oops\n", false), "oops");
        assert_eq!(stderr_message(b"a\r\nb\n\n", false), "a\nb");
        // QA: the joined-mode error started mid-word ("...brary"). The cause (first line)
        // comes first, then the last whole lines that fit.
        let mut raw = String::from(
            "[libx264 @ 0x5581] width not divisible by 2 (853x481)\n\
             [vost#0:0/libx264 @ 0x5582] Error while opening encoder - maybe incorrect parameters\n",
        );
        for i in 0..60 {
            raw.push_str(&format!(
                "[concat @ 0x55] Some noise line number {i} from a library\n"
            ));
        }
        raw.push_str("Conversion failed!\n");
        let m = stderr_message(raw.as_bytes(), false);
        assert!(
            m.starts_with("[libx264 @ 0x5581] width not divisible by 2 (853x481)\n…\n"),
            "{m}"
        );
        assert!(m.ends_with("\nConversion failed!"), "{m}");
        assert!(
            m.chars().count() <= ERROR_MSG_CHARS,
            "{}",
            m.chars().count()
        );
        for l in m.lines().skip(2) {
            assert!(raw.lines().any(|r| r == l), "partial line {l:?}");
        }
        // Start of the stream dropped: skip the partial first line, lead with an error line.
        let m = stderr_message(&raw.as_bytes()[20..], true);
        assert!(
            m.starts_with("[vost#0:0/libx264 @ 0x5582] Error while opening"),
            "{m}"
        );
        // One huge line is cut with an ellipsis, never more than the cap.
        let long = "x".repeat(5000);
        let m = stderr_message(format!("{long}\n{long}\nend").as_bytes(), false);
        assert!(
            m.chars().count() <= ERROR_MSG_CHARS && m.ends_with("end"),
            "{m}"
        );
        assert!(m.starts_with("xxx") && m.contains('…'));
    }

    #[test]
    fn probe_json_sar_and_range() {
        let j = br#"{"streams":[{"codec_type":"video","width":1440,"height":1080,
            "r_frame_rate":"25/1","sample_aspect_ratio":"4:3","pix_fmt":"yuv420p"}],
            "format":{"duration":"5"}}"#;
        let i = parse_probe_json(j).unwrap();
        assert_eq!((i.sar, i.full_range), ((4, 3), false));
        let j = br#"{"streams":[{"codec_type":"video","width":640,"height":360,
            "r_frame_rate":"30/1","sample_aspect_ratio":"0:1","pix_fmt":"yuvj420p"}],
            "format":{"duration":"5"}}"#;
        let i = parse_probe_json(j).unwrap();
        assert_eq!((i.sar, i.full_range), ((1, 1), true));
        let j = br#"{"streams":[{"codec_type":"video","width":640,"height":360,
            "r_frame_rate":"30/1","color_range":"pc","pix_fmt":"yuv420p"}],
            "format":{"duration":"5"}}"#;
        assert!(parse_probe_json(j).unwrap().full_range);
        // Rotated by 90 degrees: the displayed picture's pixels are 3:4.
        let j = br#"{"streams":[{"codec_type":"video","width":1440,"height":1080,
            "r_frame_rate":"25/1","sample_aspect_ratio":"4:3",
            "side_data_list":[{"rotation":90}]}],"format":{"duration":"5"}}"#;
        assert_eq!(parse_probe_json(j).unwrap().sar, (3, 4));
    }

    #[test]
    fn disk_full_names_the_folder() {
        let e = locate_disk_full(
            CoreError::Ffmpeg("[out#0/nut] Error muxing: No space left on device".into()),
            Place::Temp(Path::new("/tmp")),
        );
        let m = e.to_string();
        assert!(matches!(e, CoreError::DiskFull(_)));
        assert!(
            m.starts_with("Not enough free disk space for the temporary files"),
            "{m}"
        );
        assert!(m.contains("(/tmp)"), "{m}");
        let m = locate_disk_full(
            CoreError::Ffmpeg("write failed (os error 112)".into()),
            Place::Output(Path::new("/o")),
        )
        .to_string();
        assert!(
            m.starts_with("Not enough free disk space in the output folder (/o)"),
            "{m}"
        );
        let other = CoreError::Ffmpeg("Invalid data".into());
        assert_eq!(
            locate_disk_full(other.clone(), Place::Output(Path::new("/o"))),
            other
        );
    }
}
