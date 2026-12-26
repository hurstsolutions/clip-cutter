//! The activity log (DESIGN.md "Activity log"): one line per step or per line a tool prints,
//! cleaned (no ANSI codes, no URLs other than canonical watch URLs, no cookie or
//! authorization values, the home folder as `~`, at most 500 characters) and limited (at most
//! 20 lines per second per tool run, repeating progress lines at most once every 2 s).
//!
//! Every tool run (yt-dlp, ffmpeg, ffprobe) passes its lines through one [`Feed`], which
//! does the cleaning and limiting in one place before they reach the caller's sink.
use std::time::{Duration, Instant};

/// Most characters in one line of text.
pub const MAX_TEXT_CHARS: usize = 500;
/// Most lines per second from one tool run.
pub const MAX_PER_SEC: u32 = 20;
/// Repeating progress lines go out at most once per this interval.
pub const PROGRESS_EVERY: Duration = Duration::from_secs(2);
/// Lines of a tool's stderr kept with an error.
pub const TAIL_LINES: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum Source {
    #[serde(rename = "app")]
    App,
    #[serde(rename = "yt-dlp")]
    YtDlp,
    #[serde(rename = "ffmpeg")]
    Ffmpeg,
    #[serde(rename = "ffprobe")]
    Ffprobe,
    #[serde(rename = "deno")]
    Deno,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::App => "app",
            Source::YtDlp => "yt-dlp",
            Source::Ffmpeg => "ffmpeg",
            Source::Ffprobe => "ffprobe",
            Source::Deno => "deno",
        }
    }
}

/// One line of the activity log, before the app adds the job id and the time.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityLine {
    pub level: Level,
    pub source: Source,
    pub text: String,
    /// A repeating progress line (yt-dlp download percentages, ffmpeg frame/time): collapsed
    /// to at most one every [`PROGRESS_EVERY`].
    pub progress: bool,
}

impl ActivityLine {
    pub fn new(level: Level, source: Source, text: impl Into<String>) -> Self {
        Self {
            level,
            source,
            text: text.into(),
            progress: false,
        }
    }

    /// An `info` line from the app itself.
    pub fn app(text: impl Into<String>) -> Self {
        Self::new(Level::Info, Source::App, text)
    }

    pub fn progress(source: Source, text: impl Into<String>) -> Self {
        Self {
            progress: true,
            ..Self::new(Level::Info, source, text)
        }
    }
}

/// Where activity lines go.
pub type Sink<'a> = &'a mut dyn FnMut(ActivityLine);

/// A sink that drops everything (tests, callers without a log).
pub fn discard(_: ActivityLine) {}

// ---------------------------------------------------------------------------
// Cleaning
// ---------------------------------------------------------------------------

/// The user's home folder, as written in paths (`HOME`, on Windows `USERPROFILE`).
pub fn home_dir() -> Option<String> {
    static HOME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        std::env::var(var)
            .ok()
            .map(|h| h.trim_end_matches(['/', '\\']).to_string())
            .filter(|h| h.chars().count() >= 2)
    })
    .clone()
}

/// The app's own folders (install, resources, app data, logs, temp), whose paths stay in the
/// log. Unset (tests, cc-cli): no path is hidden.
static APP_FOLDERS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// From now on, [`clean_text`] hides absolute paths outside the home folder and outside
/// `folders` (see [`hide_foreign_paths`]). Only the first call counts.
pub fn set_app_folders(folders: impl IntoIterator<Item = std::path::PathBuf>) {
    let home = home_dir();
    let list = folders
        .into_iter()
        .map(|f| {
            let s = f.to_string_lossy();
            let s = s.trim_end_matches(['/', '\\']);
            match home.as_deref() {
                Some(h) => replace_home(s, h),
                None => s.to_string(),
            }
        })
        .filter(|s| s.chars().count() >= 2)
        .collect();
    let _ = APP_FOLDERS.set(list);
}

/// [`clean_text_with`] with the real home folder, and paths outside it and outside the app's
/// folders hidden once [`set_app_folders`] was called.
pub fn clean_text(raw: &str) -> String {
    let s = clean_text_with(raw, home_dir().as_deref());
    match APP_FOLDERS.get() {
        Some(f) => cap_chars(&hide_foreign_paths(&s, f), MAX_TEXT_CHARS),
        None => s,
    }
}

const HIDDEN_PATH: &str = "<path>";

/// A Windows path without its verbatim prefix: `\\?\C:\x` as `C:\x`, `\\?\UNC\srv\x` as
/// `\\srv\x`.
fn without_verbatim(p: &str) -> std::borrow::Cow<'_, str> {
    if let Some(r) = p.strip_prefix("\\\\?\\UNC\\") {
        format!("\\\\{r}").into()
    } else if let Some(r) = p.strip_prefix("\\\\?\\") {
        r.into()
    } else {
        p.into()
    }
}

/// Where a path may start: the line start, after a space, a quote, `(`, `[` or `=`.
fn path_boundary(prev: Option<char>) -> bool {
    prev.is_none_or(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '(' | '[' | '='))
}

/// Length of an absolute path starting at the start of `s`, if one does: `/x...`,
/// `C:\...` / `C:/...`, or `\\server...`.
fn abs_path_len(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let is_abs = (b.len() >= 2 && b[0] == b'/' && !b[1].is_ascii_whitespace() && b[1] != b'/')
        || (b.len() >= 4
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && matches!(b[2], b'\\' | b'/')
            && !b[3].is_ascii_whitespace())
        || (b.len() >= 3 && b[0] == b'\\' && b[1] == b'\\' && b[2].is_ascii_alphanumeric())
        // Windows' verbatim and device forms: `\\?\D:\...`, `\\?\UNC\server\...`, `\\.\...`.
        || (b.len() >= 5 && b.starts_with(b"\\\\") && matches!(b[2], b'?' | b'.') && b[3] == b'\\');
    if !is_abs {
        return None;
    }
    let stop = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | ',' | ';');
    let mut end = s.find(stop).unwrap_or(s.len());
    // A name with spaces: later words that still contain a separator belong to it
    // ("/Volumes/My Drive/a.mp4").
    loop {
        let rest = &s[end..];
        let word_start = rest.len() - rest.trim_start_matches(' ').len();
        if word_start == 0 || word_start == rest.len() {
            break;
        }
        let word = &rest[word_start..];
        let wlen = word.find(stop).unwrap_or(word.len());
        if !word[..wlen].contains(['/', '\\']) || abs_path_len(&word[..wlen]).is_some() {
            break;
        }
        end += word_start + wlen;
    }
    Some(end)
}

/// Absolute paths outside the home folder (already shown as `~`) and outside `allowed`
/// become `<path>`: the names of other drives and shared folders stay out of the log. A path
/// is kept when it is one of `allowed` or inside one (on a separator boundary; any letter
/// case for Windows-style paths).
pub fn hide_foreign_paths(s: &str, allowed: &[String]) -> String {
    let inside = |p: &str| {
        // `..` could climb out of an allowed folder.
        if p.split(['/', '\\']).any(|c| c == "..") {
            return false;
        }
        let p = &*without_verbatim(p);
        // In the home folder (`\\?\~\...` once the home was replaced): shown as `~`.
        if p.starts_with('~') {
            return true;
        }
        allowed.iter().any(|a| {
            let a = &*without_verbatim(a);
            let windows = a.contains('\\') || a.as_bytes().get(1) == Some(&b':');
            let head = p.get(..a.len());
            let same = match head {
                Some(h) if windows => h.eq_ignore_ascii_case(a),
                Some(h) => h == a,
                None => false,
            };
            same && p[a.len()..]
                .chars()
                .next()
                .is_none_or(|c| c == '/' || c == '\\')
        })
    };
    let mut out = String::with_capacity(s.len());
    let mut prev: Option<char> = None;
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        if path_boundary(prev) {
            if let Some(mut n) = abs_path_len(rest) {
                // A quoted path runs to its closing quote, spaces and all.
                if let Some(q) = prev.filter(|c| matches!(c, '"' | '\'')) {
                    if let Some(close) = rest.find(q) {
                        n = n.max(close);
                    }
                }
                let p = &rest[..n];
                out.push_str(if inside(p) { p } else { HIDDEN_PATH });
                prev = p.chars().next_back();
                i += n;
                continue;
            }
        }
        let c = rest.chars().next().expect("not at the end");
        out.push(c);
        prev = Some(c);
        i += c.len_utf8();
    }
    out
}

/// One line of text made safe for the activity log and the log file: ANSI escape codes and
/// control characters removed, cookie / authorization values hidden, URLs other than the
/// canonical `https://www.youtube.com/watch?v=ID` replaced by `<url>`, `home` shown as `~`,
/// trimmed and cut to [`MAX_TEXT_CHARS`]. Cleaning a cleaned line changes nothing.
pub fn clean_text_with(raw: &str, home: Option<&str>) -> String {
    let s = strip_controls(raw);
    let s = hide_proxy_map(&s);
    let s = hide_secrets(&s);
    let s = replace_urls(&s);
    let s = match home {
        Some(h) if h.chars().count() >= 2 => replace_home(&s, h),
        _ => s,
    };
    cap_chars(s.trim(), MAX_TEXT_CHARS)
}

/// Cut `s` to at most `max` characters, ending in "…" when cut.
pub fn cap_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// ANSI / VT escape sequences, C0 and C1 control characters and bidi controls removed; tabs
/// and line breaks become spaces.
fn strip_controls(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\u{1b}' => match it.next() {
                // CSI: parameters and intermediates, then one final byte 0x40..=0x7E.
                Some('[') => {
                    for c in it.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC (and DCS/PM/APC): up to BEL or ST (ESC \).
                Some(']' | 'P' | '^' | '_') => {
                    while let Some(c) = it.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            if it.peek() == Some(&'\\') {
                                it.next();
                            }
                            break;
                        }
                    }
                }
                // Two-character escapes (ESC c, ESC 7, ...).
                _ => {}
            },
            '\u{9b}' => {
                for c in it.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&c) {
                        break;
                    }
                }
            }
            '\t' | '\n' | '\r' => out.push(' '),
            c if c.is_control() => {}
            '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
            c => out.push(c),
        }
    }
    out
}

/// yt-dlp's `-v` prints `[debug] Proxy map: {...}` with the system's proxies and no-proxy
/// host list (company host names): the value is hidden.
fn hide_proxy_map(s: &str) -> String {
    const KEY: &str = "Proxy map:";
    match s.find(KEY) {
        Some(p) if !s[p + KEY.len()..].trim_start().starts_with(HIDDEN) => {
            let rest = s[p + KEY.len()..].trim();
            if rest.is_empty() || rest == "{}" {
                s.to_string()
            } else {
                format!("{} {HIDDEN}", &s[..p + KEY.len()])
            }
        }
        _ => s.to_string(),
    }
}

/// Words after which the rest of the line is a secret value.
const SECRET_KEYS: [&str; 5] = [
    "set-cookie",
    "cookie",
    "authorization",
    "x-goog-authuser",
    "bearer",
];
const HIDDEN: &str = "[hidden]";

/// Everything after `Cookie:` / `cookie=` / `Authorization: ` / `Bearer ` (any case, also
/// quoted as in a printed dict) is replaced by `[hidden]`.
fn hide_secrets(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let mut best: Option<usize> = None;
    for key in SECRET_KEYS {
        let mut from = 0;
        while let Some(pos) = lower[from..].find(key) {
            let start = from + pos;
            let end = start + key.len();
            from = end;
            // Whole word only ("cookies" in "--no-cookies" is not a value).
            let before_ok = lower[..start]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '-');
            let rest = &lower[end..];
            let after = rest.trim_start_matches(['\'', '"']);
            let value_follows = if key == "bearer" {
                rest.starts_with(' ') && !rest.trim_start().is_empty()
            } else {
                let after = after.trim_start();
                (after.starts_with(':') || after.starts_with('='))
                    && !after[1..].trim_start().starts_with(HIDDEN)
            };
            if before_ok && value_follows {
                let cut = if key == "bearer" {
                    end
                } else {
                    end + rest.find([':', '=']).map_or(0, |i| i + 1)
                };
                best = Some(best.map_or(cut, |b: usize| b.min(cut)));
                break;
            }
        }
    }
    match best {
        Some(cut) => format!("{} {HIDDEN}", s[..cut].trim_end()),
        None => s.to_string(),
    }
}

const CANONICAL_PREFIX: &str = "https://www.youtube.com/watch?v=";

fn is_video_id(s: &str) -> bool {
    s.len() == 11
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn url_end(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '"' | '\'' | '<' | '>' | '`' | '(' | ')' | '[' | ']' | '{' | '}'
        )
}

/// Every `http://` / `https://` URL becomes `<url>`, except a canonical watch URL, which is
/// kept as `https://www.youtube.com/watch?v=ID` (any further parameters dropped).
fn replace_urls(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let rest = &lower[i..];
        let next = [rest.find("https://"), rest.find("http://")]
            .into_iter()
            .flatten()
            .min();
        let Some(off) = next else {
            out.push_str(&s[i..]);
            break;
        };
        let start = i + off;
        out.push_str(&s[i..start]);
        let len = s[start..].find(url_end).unwrap_or(s.len() - start);
        let url = &s[start..start + len];
        // Trailing punctuation belongs to the sentence, not the URL.
        let trimmed = url.trim_end_matches(['.', ',', ';', ':', '!', '?']);
        let tail = &url[trimmed.len()..];
        let canonical = trimmed
            .strip_prefix(CANONICAL_PREFIX)
            .and_then(|r| r.get(..11).map(|id| (id, &r[11..])))
            .filter(|(id, after)| {
                is_video_id(id) && (after.is_empty() || after.starts_with(['&', '#']))
            })
            .map(|(id, _)| format!("{CANONICAL_PREFIX}{id}"));
        match canonical {
            Some(c) => out.push_str(&c),
            None => out.push_str("<url>"),
        }
        out.push_str(tail);
        i = start + len;
    }
    out
}

/// `home` (and on Windows the same path with `/` or in any letter case) shown as `~`.
fn replace_home(s: &str, home: &str) -> String {
    let windows = cfg!(windows) || home.contains('\\');
    let mut out = replace_path_prefix(s, home, windows);
    if windows {
        out = replace_path_prefix(&out, &home.replace('\\', "/"), true);
    }
    out
}

/// `s` with every `prefix` that is a whole leading part of a path replaced by `~`: not
/// glued to a name before it, and followed by a separator or the end of the path
/// (`/home/bob/x`, not `/home/bobby/x`). `any_case`: Windows paths (`C:\users\bob`).
fn replace_path_prefix(s: &str, prefix: &str, any_case: bool) -> String {
    if prefix.is_empty() {
        return s.to_string();
    }
    let name_char = |c: char| c.is_alphanumeric() || matches!(c, '/' | '\\' | '.' | '_' | '-');
    let lower = any_case.then(|| prefix.to_lowercase());
    let mut out = String::with_capacity(s.len());
    let mut prev: Option<char> = None;
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        let head = rest.get(..prefix.len());
        let same = match (head, &lower) {
            (Some(h), Some(l)) => h.to_lowercase() == *l,
            (Some(h), None) => h == prefix,
            (None, _) => false,
        };
        let after = rest[if same { prefix.len() } else { 0 }..].chars().next();
        let ends = after.is_none_or(|c| {
            c == '/'
                || c == '\\'
                || c.is_whitespace()
                || matches!(c, '"' | '\'' | ')' | ']' | ',' | ';' | ':')
        });
        // Windows' verbatim form (what canonicalize returns): `\\?\C:\Users\bob`.
        let verbatim = s[..i].ends_with("\\\\?\\") || s[..i].ends_with("\\\\.\\");
        if same && ends && (verbatim || prev.is_none_or(|c| !name_char(c))) {
            out.push('~');
            prev = Some('~');
            i += prefix.len();
            continue;
        }
        let c = rest.chars().next().expect("not at the end");
        out.push(c);
        prev = Some(c);
        i += c.len_utf8();
    }
    out
}

/// The last `n` non-empty lines of `raw` (a tool's stderr), each cleaned, one per line.
pub fn tail_lines(raw: &str, n: usize) -> String {
    let lines: Vec<String> = raw
        .split(['\n', '\r'])
        .map(clean_text)
        .filter(|l| !l.is_empty())
        .collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

// ---------------------------------------------------------------------------
// Limiting
// ---------------------------------------------------------------------------

/// Collapses repeating progress lines and caps the number of lines per second.
#[derive(Debug)]
pub struct Limiter {
    max_per_sec: Option<u32>,
    window: Option<Instant>,
    in_window: u32,
    /// `debug` lines sent in the current window: at most half the cap, so a burst of
    /// yt-dlp's `-v` lines cannot crowd out its warnings and steps.
    debug_in_window: u32,
    dropped: u32,
    dropped_source: Source,
    last_progress: Option<Instant>,
    pending: Option<ActivityLine>,
}

impl Default for Limiter {
    fn default() -> Self {
        Self::new(Some(MAX_PER_SEC))
    }
}

impl Limiter {
    /// `max_per_sec: None` passes every line (progress lines are still collapsed).
    pub fn new(max_per_sec: Option<u32>) -> Self {
        Self {
            max_per_sec,
            window: None,
            in_window: 0,
            debug_in_window: 0,
            dropped: 0,
            dropped_source: Source::App,
            last_progress: None,
            pending: None,
        }
    }

    /// The lines to send now for `line` arriving at `now` (none, the line, or a note about
    /// skipped lines and the line).
    pub fn admit(&mut self, line: ActivityLine, now: Instant) -> Vec<ActivityLine> {
        let mut out = Vec::new();
        if line.progress {
            let due = self
                .last_progress
                .is_none_or(|t| now.duration_since(t) >= PROGRESS_EVERY);
            if !due {
                self.pending = Some(line);
                return out;
            }
            self.pending = None;
            if self.pass(&line, now, &mut out) {
                self.last_progress = Some(now);
            }
            return out;
        }
        // The latest progress state goes out before the next ordinary line (e.g. 100 %
        // before "[Merger] Merging formats"). Not before a debug line: with `-v` those can
        // come between every two progress lines, and would undo the collapsing.
        if line.level != Level::Debug {
            if let Some(p) = self.pending.take() {
                if self.pass(&p, now, &mut out) {
                    self.last_progress = Some(now);
                }
            }
        }
        self.pass(&line, now, &mut out);
        out
    }

    /// What is still held back at the end of a run: the latest progress line and a note
    /// about skipped lines.
    pub fn finish(&mut self) -> Vec<ActivityLine> {
        let mut out = Vec::new();
        if let Some(p) = self.pending.take() {
            out.push(p);
        }
        self.flush_dropped(&mut out);
        out
    }

    fn flush_dropped(&mut self, out: &mut Vec<ActivityLine>) {
        if self.dropped > 0 {
            let n = self.dropped;
            self.dropped = 0;
            out.push(ActivityLine::new(
                Level::Debug,
                self.dropped_source,
                format!("({n} more line{} not shown)", if n == 1 { "" } else { "s" }),
            ));
        }
    }

    /// Apply the per-second cap; lines from the app itself and error lines are never
    /// dropped, and debug lines may use at most half of each second's lines.
    fn pass(&mut self, line: &ActivityLine, now: Instant, out: &mut Vec<ActivityLine>) -> bool {
        let Some(max) = self.max_per_sec else {
            out.push(line.clone());
            return true;
        };
        let new_window = self
            .window
            .is_none_or(|w| now.duration_since(w) >= Duration::from_secs(1));
        if new_window {
            self.window = Some(now);
            self.in_window = 0;
            self.debug_in_window = 0;
            if self.dropped > 0 {
                self.flush_dropped(out);
                self.in_window += 1;
            }
        }
        let debug = line.level == Level::Debug;
        let room = if debug {
            self.in_window < max && self.debug_in_window < max / 2
        } else {
            self.in_window < max
        };
        if line.source == Source::App || line.level == Level::Error || room {
            self.in_window += 1;
            if debug {
                self.debug_in_window += 1;
            }
            out.push(line.clone());
            true
        } else {
            self.dropped += 1;
            self.dropped_source = line.source;
            false
        }
    }
}

/// A tool run's activity: lines are cleaned and limited, then passed to the sink. Whatever is
/// held back is sent when the feed is dropped.
pub struct Feed<'a> {
    sink: Sink<'a>,
    limiter: Limiter,
}

impl<'a> Feed<'a> {
    pub fn new(sink: Sink<'a>) -> Self {
        Self {
            sink,
            limiter: Limiter::default(),
        }
    }

    /// Every line passes (still cleaned; progress lines still collapsed). For short runs
    /// whose whole output must be logged, such as `yt-dlp -U`.
    pub fn unlimited(sink: Sink<'a>) -> Self {
        Self {
            sink,
            limiter: Limiter::new(None),
        }
    }

    pub fn push(&mut self, mut line: ActivityLine) {
        line.text = clean_text(&line.text);
        if line.text.is_empty() {
            return;
        }
        for l in self.limiter.admit(line, Instant::now()) {
            (self.sink)(l);
        }
    }

    /// An `info` line from the app.
    pub fn app(&mut self, text: impl Into<String>) {
        self.push(ActivityLine::app(text));
    }
}

impl Drop for Feed<'_> {
    fn drop(&mut self) {
        for l in self.limiter.finish() {
            (self.sink)(l);
        }
    }
}

/// "12.3 s" / "850 ms": how long a step took, for the log.
pub fn elapsed_text(d: Duration) -> String {
    if d < Duration::from_secs(1) {
        format!("{} ms", d.as_millis())
    } else {
        format!("{:.1} s", d.as_secs_f64())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(s: &str) -> String {
        clean_text_with(s, Some("/Users/ann"))
    }

    #[test]
    fn strips_ansi_and_controls() {
        assert_eq!(c("\u{1b}[0;31mERROR:\u{1b}[0m bad"), "ERROR: bad");
        assert_eq!(c("\u{1b}]0;title\u{7}text"), "text");
        assert_eq!(c("\u{1b}]8;;x\u{1b}\\link"), "link");
        assert_eq!(c("a\tb\u{0}c\u{7f}d\u{202e}e"), "a bcde");
        assert_eq!(c("\u{9b}2Kx"), "x");
    }

    #[test]
    fn caps_length() {
        let long = "é".repeat(800);
        let out = c(&long);
        assert_eq!(out.chars().count(), MAX_TEXT_CHARS);
        assert!(out.ends_with('…'));
        assert_eq!(c(&out), out, "idempotent");
    }

    #[test]
    fn home_becomes_tilde() {
        assert_eq!(
            c("[download] Destination: /Users/ann/Movies/x.mp4"),
            "[download] Destination: ~/Movies/x.mp4"
        );
        assert_eq!(clean_text_with("/Users/ann/x", None), "/Users/ann/x");
        assert_eq!(
            clean_text_with(r"C:\Users\Ann\Videos\a.mp4", Some(r"C:\Users\Ann")),
            r"~\Videos\a.mp4"
        );
        assert_eq!(
            clean_text_with(r"c:\users\ann\x and C:/Users/Ann/y", Some(r"C:\Users\Ann")),
            r"~\x and ~/y"
        );
    }

    #[test]
    fn proxy_map_is_hidden() {
        assert_eq!(
            c("[debug] Proxy map: {'http': 'http://proxy.corp:8080', 'no': 'intranet.corp,10.0.0.0/8'}"),
            "[debug] Proxy map: [hidden]"
        );
        assert_eq!(c("[debug] Proxy map: {}"), "[debug] Proxy map: {}");
        let once = c("[debug] Proxy map: {'no': 'a.corp'}");
        assert_eq!(c(&once), once, "idempotent");
    }

    #[test]
    fn paths_outside_home_and_app_folders_are_hidden() {
        let allowed = [
            "/Applications/ClipCutter.app/Contents".to_string(),
            "/var/folders/xy/T".to_string(),
            r"C:\Program Files\ClipCutter".to_string(),
        ];
        let h = |s: &str| hide_foreign_paths(s, &allowed);
        assert_eq!(
            h("[download] Destination: /Volumes/Client X/Secret project/a.mp4"),
            "[download] Destination: <path>"
        );
        assert_eq!(
            h("Saved '/Volumes/Backup/b.mp4' and ~/Movies/c.mp4"),
            "Saved '<path>' and ~/Movies/c.mp4"
        );
        assert_eq!(
            h("ffmpeg: /Applications/ClipCutter.app/Contents/MacOS/ffmpeg -> 7.1"),
            "ffmpeg: /Applications/ClipCutter.app/Contents/MacOS/ffmpeg -> 7.1"
        );
        // A look-alike prefix is not the app's folder.
        assert_eq!(h("/Applications/ClipCutter.app/ContentsX/y"), "<path>");
        assert_eq!(
            h("work in /var/folders/xy/T/clipcutter-abc"),
            "work in /var/folders/xy/T/clipcutter-abc"
        );
        assert_eq!(
            h(r"run c:\program files\clipcutter\yt-dlp.exe and D:\Clients\x.mp4"),
            r"run c:\program files\clipcutter\yt-dlp.exe and <path>"
        );
        assert_eq!(h(r"share \\server\videos\a.mp4 ok"), "share <path> ok");
        assert_eq!(
            h("--ffmpeg-location=/opt/ff/ffmpeg"),
            "--ffmpeg-location=<path>"
        );
        // Not paths.
        for s in [
            "3.1 MB/s",
            "clip 1/2",
            "a / b",
            "and/or",
            "<url> done",
            "x // y",
            "http:/ nope",
        ] {
            assert_eq!(h(s), s);
        }
        let once = h("Destination: /Volumes/A B/c.mp4 done");
        assert_eq!(once, "Destination: <path> done");
        assert_eq!(h(&once), once, "idempotent");
    }

    /// Security review 10: names of other folders leaked through these.
    #[test]
    fn path_hiding_gaps() {
        let allowed = [
            "/tmp".to_string(),
            r"~\AppData\Local\Temp".to_string(),
            r"\\?\D:\Temp".to_string(),
        ];
        let h = |s: &str| hide_foreign_paths(&clean_text_with(s, Some("/home/bob")), &allowed);
        // A home folder's look-alike is not the home folder.
        assert_eq!(h("in /home/bobby/Clients/a.mp4"), "in <path>");
        assert_eq!(h("in /home/bob/Clients/a.mp4"), "in ~/Clients/a.mp4");
        assert_eq!(h("in /home/bob"), "in ~");
        assert_eq!(h("deno:/home/bob/x"), "deno:~/x");
        assert_eq!(h("/mnt/home/bob/x"), "<path>");
        // A quoted path with spaces is hidden up to its closing quote.
        assert_eq!(
            h("Output #0, mp4, to '/Volumes/Client X/My secret file.mp4':"),
            "Output #0, mp4, to '<path>':"
        );
        assert_eq!(
            h(r#"Merging formats into "/Volumes/A B/c d.mp4" now"#),
            r#"Merging formats into "<path>" now"#
        );
        assert_eq!(
            h("work '/tmp/clipcutter-x/a b.mp4'"),
            "work '/tmp/clipcutter-x/a b.mp4'"
        );
        // `..` climbs out of an allowed folder.
        assert_eq!(h("/tmp/../Volumes/Client/x.mp4"), "<path>");
        // Windows verbatim paths (what canonicalize returns).
        assert_eq!(h(r"at \\?\E:\Clients\x.mp4 now"), "at <path> now");
        assert_eq!(h(r"at \\?\UNC\server\share\x.mp4"), "at <path>");
        assert_eq!(
            h(r"at \\?\D:\Temp\clipcutter-ab\x.mp4"),
            r"at \\?\D:\Temp\clipcutter-ab\x.mp4"
        );
        assert_eq!(h(r"at D:\Temp\y"), r"at D:\Temp\y");
        let win =
            |s: &str| hide_foreign_paths(&clean_text_with(s, Some(r"C:\Users\Bob")), &allowed);
        assert_eq!(
            win(r"at \\?\C:\Users\Bob\AppData\Local\Temp\clipcutter-ab\x.mp4"),
            r"at \\?\~\AppData\Local\Temp\clipcutter-ab\x.mp4"
        );
        assert_eq!(
            win(r"at \\?\c:\users\bob\Videos\x.mp4"),
            r"at \\?\~\Videos\x.mp4"
        );
        assert_eq!(win(r"at C:\Users\Bobby\x.mp4"), "at <path>");
        assert_eq!(win("at C:/Users/Bob/Videos/x.mp4"), "at ~/Videos/x.mp4");
        for s in [
            "in /home/bobby/Clients/a.mp4",
            "to '/Volumes/Client X/My secret file.mp4':",
            r"at \\?\E:\Clients\x.mp4",
        ] {
            let once = h(s);
            assert_eq!(h(&once), once, "idempotent");
        }
    }

    #[test]
    fn urls_other_than_canonical_are_dropped() {
        assert_eq!(
            c("[youtube] Extracting URL: https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            "[youtube] Extracting URL: https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        );
        assert_eq!(
            c("x https://www.youtube.com/watch?v=dQw4w9WgXcQ&bpctr=9999&has_verified=1 y"),
            "x https://www.youtube.com/watch?v=dQw4w9WgXcQ y"
        );
        assert_eq!(
            c("GET https://rr3---sn-abc.googlevideo.com/videoplayback?expire=1&sig=SECRET done"),
            "GET <url> done"
        );
        assert_eq!(c("see HTTP://example.com/a."), "see <url>.");
        assert_eq!(c("'https://youtu.be/dQw4w9WgXcQ'"), "'<url>'");
        assert_eq!(
            c("https://www.youtube.com/watch?v=dQw4w9WgXcQxx"),
            "<url>",
            "not an 11-char id"
        );
        assert_eq!(c("no url here: http:/ nope"), "no url here: http:/ nope");
    }

    #[test]
    fn secrets_are_hidden() {
        assert_eq!(c("Cookie: SID=abc; HSID=def"), "Cookie: [hidden]");
        assert_eq!(
            c("[debug] headers {'Cookie': 'SID=abc', 'User-Agent': 'x'}"),
            "[debug] headers {'Cookie': [hidden]"
        );
        assert_eq!(
            c("authorization=SAPISIDHASH 123_abc"),
            "authorization= [hidden]"
        );
        assert_eq!(
            c("Authorization: Bearer ya29.token"),
            "Authorization: [hidden]"
        );
        assert_eq!(c("sent bearer ya29.token"), "sent bearer [hidden]");
        assert_eq!(c("set-cookie=VISITOR=1"), "set-cookie= [hidden]");
        // Not values: the option names in yt-dlp's own command line.
        assert_eq!(
            c("[debug] Command-line config: ['--no-cookies', '--no-cookies-from-browser']"),
            "[debug] Command-line config: ['--no-cookies', '--no-cookies-from-browser']"
        );
        let once = c("Cookie: SID=abc");
        assert_eq!(c(&once), once, "idempotent");
    }

    #[test]
    fn tail_keeps_last_lines_cleaned() {
        let raw: String = (1..=50)
            .map(|i| format!("line {i} \u{1b}[1mx\u{1b}[0m\r\n"))
            .collect();
        let t = tail_lines(&raw, TAIL_LINES);
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines.len(), 40);
        assert_eq!(lines[0], "line 11 x");
        assert_eq!(lines[39], "line 50 x");
        assert_eq!(tail_lines("\n\n", 40), "");
    }

    fn line(text: &str) -> ActivityLine {
        ActivityLine::new(Level::Info, Source::YtDlp, text)
    }

    fn texts(v: &[ActivityLine]) -> Vec<&str> {
        v.iter().map(|l| l.text.as_str()).collect()
    }

    #[test]
    fn progress_is_collapsed_to_one_per_2_s() {
        let mut l = Limiter::default();
        let t0 = Instant::now();
        let p = |s: &str| ActivityLine::progress(Source::YtDlp, s);
        assert_eq!(texts(&l.admit(p("1%"), t0)), ["1%"]);
        assert!(l.admit(p("2%"), t0 + Duration::from_millis(500)).is_empty());
        assert!(l
            .admit(p("3%"), t0 + Duration::from_millis(1900))
            .is_empty());
        assert_eq!(
            texts(&l.admit(p("4%"), t0 + Duration::from_secs(2))),
            ["4%"]
        );
        assert!(l
            .admit(p("5%"), t0 + Duration::from_millis(2100))
            .is_empty());
        // An ordinary line sends the latest held-back progress first.
        assert_eq!(
            texts(&l.admit(line("[Merger] x"), t0 + Duration::from_millis(2200))),
            ["5%", "[Merger] x"]
        );
        assert!(l
            .admit(p("6%"), t0 + Duration::from_millis(2300))
            .is_empty());
        assert_eq!(texts(&l.finish()), ["6%"]);
        assert!(l.finish().is_empty());
    }

    #[test]
    fn at_most_20_lines_per_second() {
        let mut l = Limiter::default();
        let t0 = Instant::now();
        let mut sent = 0;
        for i in 0..100 {
            sent += l
                .admit(line(&format!("l{i}")), t0 + Duration::from_millis(i))
                .len();
        }
        assert_eq!(sent, 20);
        // App lines are never dropped.
        assert_eq!(
            l.admit(ActivityLine::app("step"), t0 + Duration::from_millis(500))
                .len(),
            1
        );
        // Next second: a note about what was skipped, then the line.
        let out = l.admit(line("next"), t0 + Duration::from_millis(1000));
        assert_eq!(texts(&out), ["(80 more lines not shown)", "next"]);
        assert_eq!(out[0].level, Level::Debug);
        assert_eq!(out[0].source, Source::YtDlp);
        for i in 0..30 {
            l.admit(line("x"), t0 + Duration::from_millis(1001 + i));
        }
        assert_eq!(texts(&l.finish()), ["(12 more lines not shown)"]);
    }

    /// QA build 5: yt-dlp -v prints its debug header and its warnings within one second; the
    /// debug lines must not use up the whole second, and errors are never dropped.
    #[test]
    fn debug_burst_does_not_crowd_out_warnings_and_errors() {
        let mut l = Limiter::default();
        let t0 = Instant::now();
        let d = |s: &str| ActivityLine::new(Level::Debug, Source::YtDlp, s);
        let mut sent = Vec::new();
        for i in 0..30 {
            sent.extend(l.admit(d(&format!("[debug] {i}")), t0));
        }
        assert_eq!(sent.len(), 10, "debug lines: half of the second");
        let w = l.admit(
            ActivityLine::new(Level::Warn, Source::YtDlp, "WARNING: x"),
            t0,
        );
        assert_eq!(texts(&w), ["WARNING: x"]);
        for i in 0..20 {
            l.admit(line(&format!("info {i}")), t0);
        }
        let e = l.admit(
            ActivityLine::new(Level::Error, Source::YtDlp, "ERROR: y"),
            t0,
        );
        assert_eq!(texts(&e), ["ERROR: y"]);
    }

    #[test]
    fn debug_lines_between_progress_lines_do_not_undo_the_collapsing() {
        let mut l = Limiter::default();
        let t0 = Instant::now();
        let p = |s: &str| ActivityLine::progress(Source::YtDlp, s);
        let d = |s: &str| ActivityLine::new(Level::Debug, Source::YtDlp, s);
        let mut progress_sent = 0;
        for i in 0..8u64 {
            let at = t0 + Duration::from_millis(i * 10);
            for out in [
                l.admit(p(&format!("{i}%")), at),
                l.admit(d("[debug] x"), at),
            ] {
                progress_sent += out.iter().filter(|o| o.progress).count();
            }
        }
        assert_eq!(progress_sent, 1);
        // An ordinary line still sends the latest progress first.
        let out = l.admit(line("[Merger] x"), t0 + Duration::from_millis(100));
        assert_eq!(texts(&out), ["7%", "[Merger] x"]);
    }

    #[test]
    fn unlimited_passes_everything() {
        let mut l = Limiter::new(None);
        let t0 = Instant::now();
        let n: usize = (0..100).map(|_| l.admit(line("x"), t0).len()).sum();
        assert_eq!(n, 100);
    }

    #[test]
    fn feed_cleans_and_flushes_on_drop() {
        let mut got = Vec::new();
        {
            let mut sink = |l: ActivityLine| got.push(l);
            let mut f = Feed::new(&mut sink);
            f.push(line("\u{1b}[1mhello\u{1b}[0m https://example.com/x"));
            f.push(line("   "));
            f.push(ActivityLine::progress(Source::Ffmpeg, "frame=1"));
            f.push(ActivityLine::progress(Source::Ffmpeg, "frame=2"));
        }
        assert_eq!(texts(&got), ["hello <url>", "frame=1", "frame=2"]);
    }

    #[test]
    fn serializes_names() {
        assert_eq!(serde_json::to_string(&Source::YtDlp).unwrap(), "\"yt-dlp\"");
        assert_eq!(serde_json::to_string(&Level::Warn).unwrap(), "\"warn\"");
        assert_eq!(Source::Deno.as_str(), "deno");
    }

    #[test]
    fn elapsed() {
        assert_eq!(elapsed_text(Duration::from_millis(850)), "850 ms");
        assert_eq!(elapsed_text(Duration::from_millis(12_340)), "12.3 s");
    }
}
