//! Running ffprobe and ffmpeg: no shell, bounded output, cancellable.
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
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
    let fps = rate("avg_frame_rate")
        .or_else(|| rate("r_frame_rate"))
        .unwrap_or((0, 1));
    let duration = parse_secs(v.get("format").and_then(|f| f.get("duration")))
        .or_else(|| parse_secs(video.get("duration")))
        .ok_or_else(|| CoreError::Probe("unknown duration".into()))?;
    Ok(MediaInfo {
        duration,
        has_audio,
        width: dim("width"),
        height: dim("height"),
        fps,
    })
}

enum Progress {
    /// Output time in microseconds.
    Time(u64),
}

/// Run one job. `on_progress` gets 0.0..=1.0. Kills ffmpeg and removes the partial output on cancel.
pub fn run_ffmpeg(
    ffmpeg: &Path,
    job: &FfmpegJob,
    cancel: &Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(f32),
) -> Result<(), CoreError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(CoreError::Cancelled);
    }
    // ffmpeg runs with -n, so it would refuse anyway; checking first means we never delete a
    // file we did not create.
    if std::fs::symlink_metadata(&job.output).is_ok() {
        return Err(CoreError::Ffmpeg(format!(
            "output already exists: {}",
            job.output.display()
        )));
    }
    let mut child = command(ffmpeg)
        .args(&job.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| CoreError::Ffmpeg(format!("could not start ffmpeg: {e}")))?;
    let stdout = child.stdout.take().expect("piped");
    let stderr = child.stderr.take().expect("piped");
    let (tx, rx) = mpsc::channel();
    let out_t: JoinHandle<()> = std::thread::spawn(move || {
        // Lines are short; read_line on a BufReader keeps going until EOF.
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

    let total_us = job.expected_duration.as_micros().max(1) as f64;
    let mut last = -1.0f32;
    let mut report = |us: u64, last: &mut f32| {
        let p = ((us as f64 / total_us) as f32).clamp(0.0, 1.0);
        if p > *last {
            *last = p;
            on_progress(p);
        }
    };
    let mut cancelled = false;
    let status = wait_with(&mut child, || {
        match rx.recv_timeout(POLL) {
            Ok(Progress::Time(us)) => {
                report(us, &mut last);
                while let Ok(Progress::Time(us)) = rx.try_recv() {
                    report(us, &mut last);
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

    let remove_partial = || {
        let _ = std::fs::remove_file(&job.output);
    };
    let status = match status {
        Err(e) => {
            kill_and_wait(&mut child);
            remove_partial();
            return Err(CoreError::Ffmpeg(e.to_string()));
        }
        Ok(None) => {
            remove_partial();
            return Err(if cancelled {
                CoreError::Cancelled
            } else {
                CoreError::Ffmpeg("stopped".into())
            });
        }
        Ok(Some(st)) => st,
    };
    if !status.success() {
        remove_partial();
        let msg = stderr_message(&err);
        return Err(CoreError::Ffmpeg(if msg.is_empty() {
            status.to_string()
        } else {
            msg
        }));
    }
    if cancel.load(Ordering::SeqCst) {
        // Finished at the same moment as the cancel: honour the cancel.
        remove_partial();
        return Err(CoreError::Cancelled);
    }
    on_progress(1.0);
    Ok(())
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
