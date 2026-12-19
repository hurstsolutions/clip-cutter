//! Activity events for the UI (`activity` event) and the log file: DESIGN.md "Activity log".
use std::time::{SystemTime, UNIX_EPOCH};

use cc_core::activity::{clean_text, ActivityLine, Level, Source};
use serde::Serialize;

/// Tauri event name.
pub const ACTIVITY_EVENT: &str = "activity";

/// Payload of the `activity` event; also one line of the log file.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityEvent {
    /// `null` for work outside a job (video info, yt-dlp update, startup).
    pub job_id: Option<u64>,
    /// Milliseconds since 1970 (UTC).
    pub at: u64,
    pub level: Level,
    pub source: Source,
    pub text: String,
}

/// Milliseconds since 1970 (UTC), now.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl ActivityEvent {
    /// The event for `line`, stamped now. The text is cleaned again here, so nothing reaches
    /// the UI or the log uncleaned, whoever made the line.
    pub fn new(job_id: Option<u64>, line: ActivityLine) -> Self {
        Self::at(job_id, line, now_ms())
    }

    pub fn at(job_id: Option<u64>, line: ActivityLine, at: u64) -> Self {
        Self {
            job_id,
            at,
            level: line.level,
            source: line.source,
            text: clean_text(&line.text),
        }
    }

    /// `<ISO time> <level> <source> [job N] text` (no `[job N]` outside a job).
    pub fn log_line(&self) -> String {
        let job = self
            .job_id
            .map(|j| format!(" [job {j}]"))
            .unwrap_or_default();
        format!(
            "{} {} {}{job} {}",
            iso_utc(self.at),
            self.level.as_str(),
            self.source.as_str(),
            self.text
        )
    }
}

/// `2026-12-19T10:20:30.123Z` for milliseconds since 1970.
pub fn iso_utc(ms: u64) -> String {
    let secs = ms / 1000;
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let (y, m, d) = civil_from_days(days as i64);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        ms % 1000
    )
}

/// Days since 1970-01-01 to (year, month, day), proleptic Gregorian (Howard Hinnant's
/// `civil_from_days`).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// The log lines for a failure: the message as an error from the app, then the tool's own
/// output (`details`), one line each, from `source`.
pub fn failure_lines(message: &str, details: Option<&str>, source: Source) -> Vec<ActivityLine> {
    let mut out = vec![ActivityLine::new(
        Level::Error,
        Source::App,
        format!("Failed: {message}"),
    )];
    if let Some(d) = details.map(str::trim).filter(|d| !d.is_empty()) {
        let lines: Vec<&str> = d.lines().filter(|l| !l.trim().is_empty()).collect();
        out.push(ActivityLine::new(
            Level::Error,
            Source::App,
            format!(
                "Output of {} before it stopped ({} lines):",
                source.as_str(),
                lines.len()
            ),
        ));
        out.extend(
            lines
                .into_iter()
                .map(|l| ActivityLine::new(Level::Warn, source, l)),
        );
    }
    out
}

/// Which tool an error's raw text comes from.
pub fn error_source(raw: &str) -> Source {
    if raw.starts_with("ffmpeg") {
        Source::Ffmpeg
    } else if raw.starts_with("ffprobe") {
        Source::Ffprobe
    } else if raw.starts_with("yt-dlp") || raw.starts_with("video unavailable") {
        Source::YtDlp
    } else {
        Source::App
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_times() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_utc(1_734_600_000_123), "2024-12-19T09:20:00.123Z");
        assert_eq!(iso_utc(951_782_400_000), "2000-02-29T00:00:00.000Z");
        assert_eq!(iso_utc(4_102_444_799_999), "2099-12-31T23:59:59.999Z");
    }

    #[test]
    fn payload_and_log_line() {
        let e = ActivityEvent::at(
            Some(4),
            ActivityLine::new(Level::Debug, Source::YtDlp, "\u{1b}[1m[debug] x\u{1b}[0m"),
            0,
        );
        assert_eq!(
            serde_json::to_value(&e).unwrap(),
            serde_json::json!({"jobId": 4, "at": 0, "level": "debug", "source": "yt-dlp",
                               "text": "[debug] x"})
        );
        assert_eq!(
            e.log_line(),
            "1970-01-01T00:00:00.000Z debug yt-dlp [job 4] [debug] x"
        );
        let e = ActivityEvent::at(None, ActivityLine::app("Starting"), 0);
        assert_eq!(
            serde_json::to_value(&e).unwrap()["jobId"],
            serde_json::Value::Null
        );
        assert_eq!(e.log_line(), "1970-01-01T00:00:00.000Z info app Starting");
    }

    #[test]
    fn failure_lines_carry_the_output() {
        let l = failure_lines("yt-dlp timed out", Some("a\n\nb"), Source::YtDlp);
        let t: Vec<(Level, Source, &str)> = l
            .iter()
            .map(|l| (l.level, l.source, l.text.as_str()))
            .collect();
        assert_eq!(
            t,
            [
                (Level::Error, Source::App, "Failed: yt-dlp timed out"),
                (
                    Level::Error,
                    Source::App,
                    "Output of yt-dlp before it stopped (2 lines):"
                ),
                (Level::Warn, Source::YtDlp, "a"),
                (Level::Warn, Source::YtDlp, "b"),
            ]
        );
        assert_eq!(failure_lines("x", None, Source::App).len(), 1);
        assert_eq!(error_source("ffprobe failed: x"), Source::Ffprobe);
        assert_eq!(error_source("yt-dlp failed: x"), Source::YtDlp);
    }
}
