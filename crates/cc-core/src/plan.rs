//! Edit plan validation and ffmpeg argument building (DESIGN.md "Output modes and transitions").
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::names::{sanitize_file_stem, unique_output_path};
use crate::timecode::{format_secs, format_timecode, secs_arg_ms, to_millis};
use crate::{
    CoreError, EditPlan, FfmpegJob, FfmpegStep, MediaInfo, OutputMode, TimeRange, END_TOLERANCE,
    MAX_DISSOLVE, MAX_RANGES, MIN_DISSOLVE, MIN_RANGE,
};

/// Which ends of a clip receive a fade or dissolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ends {
    start: bool,
    end: bool,
}

/// The clips a plan produces, in output order. No ranges means the whole video. Ends up to
/// [`END_TOLERANCE`] past the media duration are clamped to it.
fn effective_ranges(plan: &EditPlan, info: &MediaInfo) -> Vec<TimeRange> {
    if plan.ranges.is_empty() {
        vec![TimeRange {
            start: Duration::ZERO,
            end: info.duration,
        }]
    } else {
        plan.ranges
            .iter()
            .map(|r| TimeRange {
                start: r.start,
                end: r.end.min(info.duration),
            })
            .collect()
    }
}

fn joined(plan: &EditPlan) -> bool {
    plan.mode == OutputMode::Joined && plan.ranges.len() > 1
}

fn dissolves(plan: &EditPlan) -> bool {
    joined(plan) && plan.transitions.between
}

fn clip_ends(plan: &EditPlan, i: usize, n: usize) -> Ends {
    let t = &plan.transitions;
    if joined(plan) {
        Ends {
            start: if i == 0 { t.fade_in } else { t.between },
            end: if i + 1 == n { t.fade_out } else { t.between },
        }
    } else {
        Ends {
            start: t.fade_in,
            end: t.fade_out,
        }
    }
}

fn uses_transitions(plan: &EditPlan) -> bool {
    plan.transitions.fade_in || plan.transitions.fade_out || dissolves(plan)
}

fn clip_label(i: usize, r: &TimeRange) -> String {
    format!(
        "Clip {} ({} - {})",
        i + 1,
        format_timecode(r.start),
        format_timecode(r.end)
    )
}

pub fn validate_plan(plan: &EditPlan, info: &MediaInfo) -> Result<(), CoreError> {
    let bad = |m: String| Err(CoreError::BadPlan(m));
    if info.duration.is_zero() {
        return bad("The video has no length.".into());
    }
    if plan.ranges.len() > MAX_RANGES {
        return bad(format!(
            "Too many ranges: {} (at most {MAX_RANGES}).",
            plan.ranges.len()
        ));
    }
    for (i, r) in plan.ranges.iter().enumerate() {
        if r.end > info.duration + END_TOLERANCE {
            return bad(format!(
                "{} ends after the end of the video ({}).",
                clip_label(i, r),
                format_timecode(info.duration)
            ));
        }
        let r = &TimeRange {
            start: r.start,
            end: r.end.min(info.duration),
        };
        if r.end <= r.start {
            return bad(format!("{}: end is not after start.", clip_label(i, r)));
        }
        if r.end - r.start < MIN_RANGE {
            return bad(format!("{} is shorter than 0.1 s.", clip_label(i, r)));
        }
    }

    let ranges = effective_ranges(plan, info);
    let n = ranges.len();
    if uses_transitions(plan) {
        let d = plan.transitions.duration;
        if d < MIN_DISSOLVE || d > MAX_DISSOLVE {
            return bad(format!(
                "Fade/dissolve duration must be between 0.1 and 5 s (got {}).",
                format_secs(d)
            ));
        }
        for (i, r) in ranges.iter().enumerate() {
            let len = r.end - r.start;
            let ends = clip_ends(plan, i, n);
            let (who, fix) = if plan.ranges.is_empty() {
                ("The video".to_string(), "Make the dissolve length shorter.")
            } else {
                (
                    clip_label(i, r),
                    "Make the clip longer or the dissolve length shorter.",
                )
            };
            if ends.start && ends.end && d * 2 >= len {
                return bad(format!(
                    "{who} is {} long; a {} fade/dissolve on both ends needs it to be longer than {}. {fix}",
                    format_secs(len),
                    format_secs(d),
                    format_secs(d * 2)
                ));
            }
            if (ends.start || ends.end) && d >= len {
                return bad(format!(
                    "{who} is {} long; it must be longer than the {} fade/dissolve. {fix}",
                    format_secs(len),
                    format_secs(d)
                ));
            }
        }
    }
    // Same frame math as the build, when the frame rate is known (after the download).
    if joined(plan) {
        if let Some(rate) = valid_rate(info.fps).map(Rate::new) {
            joined_timeline(plan, &ranges, rate)?;
        }
    }
    if plan.mode == OutputMode::Joined {
        let lens: Vec<u64> = ranges.iter().map(|r| to_millis(r.end - r.start)).collect();
        let d = if dissolves(plan) {
            to_millis(plan.transitions.duration)
        } else {
            0
        };
        if joined_length_ms(&lens, d).unwrap_or(0) == 0 {
            return bad("The joined video would be empty.".into());
        }
    }
    Ok(())
}

/// xfade offsets (ms) for joining clips of `lens` ms with dissolves of `d` ms, and the total
/// length. Offset k (for clip k+1) is the running length so far minus `d`.
/// Returns `None` if any offset would be negative.
pub(crate) fn xfade_offsets(lens: &[u64], d: u64) -> Option<(Vec<u64>, u64)> {
    let mut offsets = Vec::with_capacity(lens.len().saturating_sub(1));
    let mut running = *lens.first()?;
    for &len in &lens[1..] {
        offsets.push(running.checked_sub(d)?);
        running = (running + len).checked_sub(d)?;
    }
    Some((offsets, running))
}

fn joined_length_ms(lens: &[u64], d: u64) -> Option<u64> {
    xfade_offsets(lens, d).map(|(_, total)| total)
}

/// Audio sample rate of re-encoded clips (silence padding and joins are sample exact).
const AUDIO_RATE: u64 = 48_000;
/// Frame rate for joined edits when the input's rate is unknown or out of bounds.
const FALLBACK_RATE: (u32, u32) = (30, 1);
/// Largest frame size the black background source is made for.
const MAX_DIM: u32 = 16_384;

/// A frame rate is used only when it is between 1 and 240 fps (a hostile file could claim
/// anything).
pub(crate) fn valid_rate(r: (u32, u32)) -> Option<(u32, u32)> {
    let (n, d) = (u64::from(r.0), u64::from(r.1));
    (d > 0 && n >= d && n <= 240 * d).then_some(r)
}

/// A constant frame rate `n/d` and conversions between frames, samples and time.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Rate {
    n: u64,
    d: u64,
}

impl Rate {
    fn new((n, d): (u32, u32)) -> Self {
        Self {
            n: u64::from(n),
            d: u64::from(d),
        }
    }
    fn arg(self) -> String {
        format!("{}/{}", self.n, self.d)
    }
    /// Frames in `ms` milliseconds, rounded to nearest, at least 1.
    fn frames(self, ms: u64) -> u64 {
        let (n, d) = (u128::from(self.n), u128::from(self.d));
        ((u128::from(ms) * n * 2 + d * 1000) / (d * 2000)).max(1) as u64
    }
    /// Audio samples (at [`AUDIO_RATE`]) in `k` frames, rounded to nearest.
    fn samples(self, k: u64) -> u64 {
        let (n, d) = (u128::from(self.n), u128::from(self.d));
        ((u128::from(k) * u128::from(AUDIO_RATE) * d * 2 + n) / (2 * n)) as u64
    }
    /// Microseconds in `k` frames, rounded down.
    fn micros(self, k: u64) -> u64 {
        (u128::from(k) * u128::from(self.d) * 1_000_000 / u128::from(self.n)) as u64
    }
}

/// Seconds with six decimals.
fn secs_us(us: u64) -> String {
    format!("{}.{:06}", us / 1_000_000, us % 1_000_000)
}

/// Microseconds in `s` samples at [`AUDIO_RATE`], rounded down (no overflow for any `s`).
fn samples_us(s: u64) -> u64 {
    u64::try_from(u128::from(s) * 1_000_000 / u128::from(AUDIO_RATE)).unwrap_or(u64::MAX)
}

struct Args(Vec<OsString>);

impl Args {
    fn new() -> Self {
        let mut a = Args(Vec::new());
        // Progress goes to stdout as key=value lines. Overwrite behaviour is set per pass:
        // intermediates use -n, the final output -y on a temp file run_ffmpeg creates.
        a.extend(["-nostdin", "-hide_banner", "-nostats", "-loglevel", "error"]);
        a.extend(["-progress", "pipe:1"]);
        a
    }
    fn push(&mut self, s: impl Into<OsString>) {
        self.0.push(s.into());
    }
    fn extend<const N: usize>(&mut self, v: [&str; N]) {
        self.0.extend(v.iter().map(OsString::from));
    }
    fn input(&mut self, input: &Path, range: Option<(u64, u64)>) {
        if let Some((start, len)) = range {
            self.push("-ss");
            self.push(secs_arg_ms(start));
            self.push("-t");
            self.push(secs_arg_ms(len));
        }
        self.push("-i");
        self.push(input.as_os_str());
    }
    /// Input cut from `start_us` for `len_us` microseconds.
    fn input_us(&mut self, input: &Path, start_us: u64, len_us: u64) {
        self.push("-ss");
        self.push(secs_us(start_us));
        self.push("-t");
        self.push(secs_us(len_us));
        self.push("-i");
        self.push(input.as_os_str());
    }
    /// One of our intermediates. A short piece of detailed video can be larger than
    /// ffmpeg's default probe size (5 MB); probe it whole so its parameters are read right.
    fn intermediate_input(&mut self, input: &Path) {
        self.extend(["-probesize", "2000000000", "-analyzeduration", "600000000"]);
        self.push("-i");
        self.push(input.as_os_str());
    }
    /// A filter graph (`-filter_complex`); each one given is a separate graph.
    fn graph(&mut self, g: String) {
        self.push("-filter_complex");
        self.push(g);
    }
    fn map(&mut self, v: &str, a: Option<&str>) {
        self.push("-map");
        self.push(format!("[{v}]"));
        if let Some(a) = a {
            self.push("-map");
            self.push(format!("[{a}]"));
        }
    }
    /// Final encode; the output file is appended by run_ffmpeg.
    fn encode(&mut self, has_audio: bool) {
        self.extend([
            "-c:v", "libx264", "-preset", "veryfast", "-crf", "18", "-pix_fmt", "yuv420p",
        ]);
        if has_audio {
            self.extend(["-c:a", "aac", "-b:a", "192k"]);
        }
        self.extend(["-movflags", "+faststart"]);
    }
    /// Near-lossless intermediate, in NUT (exact time bases), with headers repeated on
    /// keyframes so segments from different runs (and settings) concatenate, and lossless,
    /// sample-exact FLAC audio. `compact`: the long-lived bodies, at CRF 12 "veryfast"
    /// (about half the size of CRF 10 "ultrafast", which matters for temporary disk space;
    /// the final output loses about 1 dB PSNR, still far above its own CRF 18). The short
    /// heads, tails and dissolves stay CRF 10 "ultrafast": they are small or deleted early,
    /// and without lookahead their encoders use far less memory (a clip pass runs up to
    /// three encoders at once).
    fn intermediate(&mut self, has_audio: bool, compact: bool, threads: &str, out: &Path) {
        let (preset, crf) = if compact {
            ("veryfast", "12")
        } else {
            ("ultrafast", "10")
        };
        self.extend([
            "-c:v",
            "libx264",
            "-preset",
            preset,
            "-crf",
            crf,
            "-pix_fmt",
            "yuv420p",
            "-threads",
            threads,
            "-bsf:v",
            "dump_extra=freq=keyframe",
        ]);
        if has_audio {
            self.extend(["-c:a", "flac"]);
        }
        self.extend(["-f", "nut"]);
        self.push(out.as_os_str());
    }
}

/// Absolute path, so it can never be read as an ffmpeg option or protocol.
fn absolute(p: &Path, what: &str) -> Result<PathBuf, CoreError> {
    let abs =
        std::path::absolute(p).map_err(|e| CoreError::BadPlan(format!("Bad {what} path: {e}")))?;
    if abs.as_os_str().to_string_lossy().starts_with('-') {
        return Err(CoreError::BadPlan(format!("Bad {what} path.")));
    }
    Ok(abs)
}

fn dims_ok(info: &MediaInfo) -> bool {
    (1..=MAX_DIM).contains(&info.width) && (1..=MAX_DIM).contains(&info.height)
}

/// `setsar` options keeping the source's sample aspect ratio exactly (`max`: setsar would
/// otherwise round e.g. 7696/7677 to 1/1); square pixels when unknown.
fn sar_arg(info: &MediaInfo) -> String {
    let (n, d) = match info.sar {
        (n, d) if n > 0 && d > 0 && n <= 65_535 && d <= 65_535 => (n, d),
        _ => (1, 1),
    };
    format!("sar={n}/{d}:max=65535")
}

/// Pixel format of every re-encode: 4:2:0 in limited ("TV") range. Full-range input is
/// converted, so black is the same level everywhere and fades end on true black.
fn yuv420(info: &MediaInfo) -> &'static str {
    if info.full_range {
        "scale=in_range=pc:out_range=tv,format=yuv420p"
    } else {
        "format=yuv420p"
    }
}

/// libx264 needs an even frame size in 4:2:0. An odd size gets one more column/row that
/// repeats its neighbour (no scaling, so no softening; the aspect changes by under 0.25 %).
fn even(v: u32) -> u32 {
    v + (v & 1)
}

/// `fillborders` smearing the added column/row of an odd-sized frame into the padding.
fn smear_odd_edges(info: &MediaInfo) -> String {
    let (r, b) = (info.width & 1, info.height & 1);
    if r + b == 0 {
        String::new()
    } else {
        format!(",fillborders=right={r}:bottom={b}:mode=smear")
    }
}

/// Pad (from the frames' own size) to an even size: exact when the size is known.
fn pad_even(info: &MediaInfo) -> String {
    if !dims_ok(info) {
        ",pad=w=ceil(iw/2)*2:h=ceil(ih/2)*2".into()
    } else if (info.width | info.height) & 1 == 1 {
        format!(
            ",pad={}:{}{}",
            even(info.width),
            even(info.height),
            smear_odd_edges(info)
        )
    } else {
        String::new()
    }
}

/// Filter chain from `[0:v]` giving exactly `k` frames at `rate` from time 0: the range's
/// frames over a black background, so a video stream that ends early keeps its last frame and
/// one with no frame in the range is black. Without a known frame size, `tpad` clones the
/// last frame instead. Always an even size in limited-range 4:2:0, with the source's sample
/// aspect ratio (anamorphic video keeps its display aspect).
fn norm_video(info: &MediaInfo, rate: Rate, k: u64) -> String {
    let r = rate.arg();
    let px = yuv420(info);
    if dims_ok(info) {
        format!(
            "[0:v]fps={r},{px}[src];color=c=black:s={}x{}:r={r},format=yuv420p[bg];\
             [bg][src]overlay=eof_action=repeat:format=yuv420,setsar={}{},\
             trim=end_frame={k},setpts=N,fps={r}",
            even(info.width),
            even(info.height),
            sar_arg(info),
            smear_odd_edges(info),
        )
    } else {
        format!(
            "[0:v]fps={r},{px}{},tpad=stop=-1:stop_mode=clone,trim=end_frame={k},setpts=N",
            pad_even(info)
        )
    }
}

/// Filter chain from `[0:a]` giving exactly `samples` samples at 48 kHz from time 0, with
/// silence where the audio stream has none (before its start or after its end).
fn norm_audio(samples: u64) -> String {
    format!("[0:a]aresample={AUDIO_RATE}:async=1:first_pts=0,apad,atrim=end_sample={samples}")
}

/// `,fade=t=in:st=0:d=D,fade=t=out:st=S:d=D` (or `afade`) for the ends that need it. `last_us`
/// is when the fade out must be complete (the audio's end).
fn fades(filter: &str, ends: Ends, last_us: u64, d_ms: u64) -> String {
    let mut s = String::new();
    let ds = secs_arg_ms(d_ms);
    if ends.start {
        s.push_str(&format!(",{filter}=t=in:st=0:d={ds}"));
    }
    if ends.end {
        let st = last_us.saturating_sub(d_ms * 1000);
        s.push_str(&format!(",{filter}=t=out:st={}:d={ds}", secs_us(st)));
    }
    s
}

/// Video fades counted in frames (`total` frames, fades of `dn` frames): exact for any frame
/// rate, and the fade out reaches black on the last frame.
fn vfades(ends: Ends, total: u64, dn: u64) -> String {
    let mut s = String::new();
    if ends.start {
        s.push_str(&format!(",fade=t=in:start_frame=0:nb_frames={dn}"));
    }
    if ends.end {
        s.push_str(&format!(
            ",fade=t=out:start_frame={}:nb_frames={dn}",
            total.saturating_sub(dn + 1)
        ));
    }
    s
}

/// Random lowercase hex, for names that must not collide.
pub(crate) fn random_tag() -> String {
    use std::hash::{BuildHasher, Hasher};
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    h.write_u32(std::process::id());
    h.write_u64(COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    format!("{:016x}", h.finish())
}

/// Build the ffmpeg jobs for a plan. Output paths are made unique at build time (and again
/// when the file is moved into place). `work_dir` is a private folder for intermediate files
/// (joined edits of two or more ranges); it must exist when the jobs run.
pub fn build_jobs(
    input: &Path,
    out_dir: &Path,
    stem: &str,
    plan: &EditPlan,
    info: &MediaInfo,
    work_dir: &Path,
) -> Result<Vec<FfmpegJob>, CoreError> {
    build(Inputs::One(input), out_dir, stem, plan, info, work_dir)
}

/// Where one clip is cut from when only parts of the video were downloaded: a section file,
/// and the time in the video at which that file's timeline starts (its time 0).
#[derive(Debug, Clone, PartialEq)]
pub struct ClipSource {
    pub input: PathBuf,
    pub offset: Duration,
}

/// [`build_jobs`] for clips cut from several section files: `sources[i]` holds clip `i` of
/// `plan.ranges` (which stay on the video's own timeline; every clip is moved onto its file's
/// timeline by `offset`). `info` describes the section files (all of one format) with
/// `duration` the end of the last one on the video's timeline. Needs at least one range.
pub fn build_jobs_from_sources(
    sources: &[ClipSource],
    out_dir: &Path,
    stem: &str,
    plan: &EditPlan,
    info: &MediaInfo,
    work_dir: &Path,
) -> Result<Vec<FfmpegJob>, CoreError> {
    if plan.ranges.is_empty() || sources.len() != plan.ranges.len() {
        return Err(CoreError::BadPlan(
            "Every clip needs the downloaded part it is cut from.".into(),
        ));
    }
    build(
        Inputs::PerClip(sources),
        out_dir,
        stem,
        plan,
        info,
        work_dir,
    )
}

#[derive(Clone, Copy)]
enum Inputs<'a> {
    One(&'a Path),
    PerClip(&'a [ClipSource]),
}

fn build(
    inputs: Inputs,
    out_dir: &Path,
    stem: &str,
    plan: &EditPlan,
    info: &MediaInfo,
    work_dir: &Path,
) -> Result<Vec<FfmpegJob>, CoreError> {
    validate_plan(plan, info)?;
    let out_dir = absolute(out_dir, "output folder")?;
    let stem = sanitize_file_stem(stem, "video");
    let mut taken = HashSet::new();
    let mut output_for = |name: String| {
        let mut p = unique_output_path(&out_dir, &name, "mp4");
        let mut n = 2;
        while taken.contains(&p) {
            p = unique_output_path(&out_dir, &format!("{name} ({n})"), "mp4");
            n += 1;
        }
        taken.insert(p.clone());
        p
    };
    let audio = info.has_audio;

    // Clip i's file, and the clip on that file's timeline.
    let ranges = effective_ranges(plan, info);
    let mut clips: Vec<(PathBuf, TimeRange)> = Vec::with_capacity(ranges.len());
    for (i, r) in ranges.iter().enumerate() {
        clips.push(match inputs {
            Inputs::One(input) => (absolute(input, "input")?, *r),
            Inputs::PerClip(sources) => {
                let s = &sources[i];
                let moved = crate::sections::translate(r, s.offset).ok_or_else(|| {
                    CoreError::BadPlan(format!(
                        "{} starts before the downloaded part it is cut from.",
                        clip_label(i, r)
                    ))
                })?;
                (absolute(&s.input, "input")?, moved)
            }
        });
    }

    // No ranges: whole video, remuxed unless fades are on.
    if plan.ranges.is_empty() && !plan.transitions.fade_in && !plan.transitions.fade_out {
        let input = &clips[0].0;
        let output = output_for(stem.clone());
        let mut a = Args::new();
        a.input(input, None);
        a.extend(["-map", "0:v:0"]);
        if audio {
            a.extend(["-map", "0:a:0"]);
        }
        a.extend(["-c", "copy", "-movflags", "+faststart"]);
        return Ok(vec![single(
            a,
            output,
            info.duration,
            "Saving the whole video".into(),
        )]);
    }

    if plan.mode == OutputMode::Separate || ranges.len() == 1 {
        let n = ranges.len();
        let mut jobs = Vec::with_capacity(n);
        for (i, (input, r)) in clips.iter().enumerate() {
            let name = if plan.ranges.is_empty() {
                stem.clone()
            } else if plan.mode == OutputMode::Joined {
                format!("{stem} - edit")
            } else {
                format!("{stem} - clip {:02}", i + 1)
            };
            let output = output_for(name);
            let label = if plan.ranges.is_empty() {
                "Saving the whole video with fades".to_string()
            } else if n == 1 {
                "Cutting the clip".to_string()
            } else {
                format!("Cutting clip {} of {n}", i + 1)
            };
            jobs.push(clip_job(
                input,
                r,
                clip_ends(plan, i, n),
                plan,
                info,
                output,
                label,
            ));
        }
        return Ok(jobs);
    }
    let output = output_for(format!("{stem} - edit"));
    joined_job(&clips, plan, info, output, work_dir).map(|j| vec![j])
}

fn single(args: Args, output: PathBuf, expected: Duration, label: String) -> FfmpegJob {
    FfmpegJob {
        prepare: vec![],
        work: None,
        files: vec![],
        args: args.0,
        output,
        expected_duration: expected,
        label,
    }
}

/// One clip, cut, padded to its exact length (both streams) and faded, in one run.
fn clip_job(
    input: &Path,
    r: &TimeRange,
    ends: Ends,
    plan: &EditPlan,
    info: &MediaInfo,
    output: PathBuf,
    label: String,
) -> FfmpegJob {
    let start = to_millis(r.start);
    let len = to_millis(r.end).saturating_sub(start);
    let d_ms = to_millis(plan.transitions.duration);
    let mut a = Args::new();
    a.input(input, Some((start, len)));
    let (mut fc, samples, total_us) = match valid_rate(info.fps).map(Rate::new) {
        Some(rate) => {
            let k = rate.frames(len);
            let mut v = norm_video(info, rate, k);
            v.push_str(&vfades(ends, k, rate.frames(d_ms)));
            (v, rate.samples(k), rate.micros(k))
        }
        // Unknown rate: keep source timing, cut by time.
        None => (
            format!(
                "[0:v]{}{},trim=end={},setpts=PTS-STARTPTS{}",
                yuv420(info),
                pad_even(info),
                secs_arg_ms(len),
                fades("fade", ends, len * 1000, d_ms)
            ),
            len.saturating_mul(AUDIO_RATE) / 1000,
            len.saturating_mul(1000),
        ),
    };
    fc.push_str("[v]");
    if audio_of(info) {
        fc.push(';');
        fc.push_str(&norm_audio(samples));
        fc.push_str(&fades("afade", ends, samples_us(samples), d_ms));
        fc.push_str("[a]");
    }
    a.graph(fc);
    a.map("v", audio_of(info).then_some("a"));
    a.encode(audio_of(info));
    single(a, output, Duration::from_micros(total_us), label)
}

fn audio_of(info: &MediaInfo) -> bool {
    info.has_audio
}

/// A piece of the joined timeline: an intermediate file with its exact length.
struct Segment {
    file: PathBuf,
    frames: u64,
    samples: u64,
}

/// Frames decoded before a piece that starts inside its clip (whole frames, so the piece's
/// frames line up with the clip's frame grid): the frames around the cut are picked from the
/// same source frames as when the clip is decoded from its start.
const PIECE_LEAD_MS: u64 = 1000;
/// Read past a piece's end (when it ends inside its clip), for the same reason.
const PIECE_SLACK_MS: u64 = 200;

/// One clip of a joined edit, written as pieces (head, body, tail) in passes of their own:
/// one decoder and one encoder per pass, so memory does not grow with the clip's length.
struct Clip<'a> {
    input: &'a Path,
    info: &'a MediaInfo,
    rate: Rate,
    audio: bool,
    start_ms: u64,
    len_ms: u64,
    /// Frames in the clip.
    frames: u64,
    /// The clip's first frame on the output timeline.
    s0: u64,
}

impl Clip<'_> {
    /// Clip-local audio sample at the start of clip-local frame `f`.
    fn ls(&self, f: u64) -> u64 {
        self.rate.samples(self.s0 + f) - self.rate.samples(self.s0)
    }

    /// Pass writing clip-local frames `f0..f1` (and their samples) to `file`. It seeks to a
    /// whole frame up to [`PIECE_LEAD_MS`] before `f0`, normalises from there exactly as a
    /// pass over the whole clip would, and drops the lead.
    fn piece(
        &self,
        f0: u64,
        f1: u64,
        compact: bool,
        threads: &str,
        file: PathBuf,
        label: &str,
    ) -> (FfmpegStep, Segment) {
        let rate = self.rate;
        let g = f0 - f0.min(rate.frames(PIECE_LEAD_MS));
        let from_us = rate.micros(g);
        let clip_us = self.len_ms.saturating_mul(1000);
        let until = f1 + rate.frames(PIECE_SLACK_MS);
        let end_us = if until >= self.frames {
            clip_us
        } else {
            rate.micros(until).min(clip_us)
        };
        let mut a = Args::new();
        a.push("-n");
        a.input_us(
            self.input,
            self.start_ms.saturating_mul(1000) + from_us,
            end_us.saturating_sub(from_us).max(1000),
        );
        let mut fc = format!(
            "{},trim=start_frame={},setpts=PTS-STARTPTS[v]",
            norm_video(self.info, rate, f1 - g),
            f0 - g
        );
        if self.audio {
            let base = self.ls(g);
            fc.push_str(&format!(
                ";{},atrim=start_sample={},asetpts=PTS-STARTPTS[a]",
                norm_audio(self.ls(f1) - base),
                self.ls(f0) - base
            ));
        }
        // One graph: a stream with no packets in the range (audio that ended earlier) is
        // padded by `apad`; in a graph of its own, ffmpeg 7.1 waits for it forever.
        a.graph(fc);
        a.map("v", self.audio.then_some("a"));
        a.intermediate(self.audio, compact, threads, &file);
        let step = FfmpegStep {
            args: a.0,
            expected_duration: Duration::from_micros(rate.micros(f1 - f0)),
            remove_after: vec![],
            label: label.to_string(),
        };
        let seg = Segment {
            file,
            frames: f1 - f0,
            samples: self.ls(f1) - self.ls(f0),
        };
        (step, seg)
    }
}

/// Pass rendering the dissolve from `tail` (end of one clip) to `head` (start of the next)
/// into `file`, then deleting both. Each input is put on the exact frame grid (`fps`) before
/// `xfade`: the frame rate ffmpeg guesses for a short, large intermediate can be wrong (a
/// detailed 1080p tail is bigger than the default probe size and read as 60 fps), and
/// `xfade` refuses inputs whose rates differ.
fn dissolve_step(
    rate: Rate,
    audio: bool,
    tail: Segment,
    head: Segment,
    file: PathBuf,
    label: String,
) -> (FfmpegStep, Segment) {
    debug_assert_eq!((tail.frames, tail.samples), (head.frames, head.samples));
    let dk = tail.frames;
    let r = rate.arg();
    // Two cloned frames past the end, cut off again by `trim`: at the end of its inputs
    // `xfade` behind `fps` sometimes (under load) dropped the last frame, one frame short.
    const PAD: &str = "tpad=stop=2:stop_mode=clone";
    let mut a = Args::new();
    a.push("-n");
    a.intermediate_input(&tail.file);
    a.intermediate_input(&head.file);
    let mut fc = format!(
        "[0:v]fps={r},{PAD}[x0];[1:v]fps={r},{PAD}[x1];\
         [x0][x1]xfade=transition=fade:duration={}:offset=0,trim=end_frame={dk},format=yuv420p[v]",
        secs_us(rate.micros(dk))
    );
    if audio {
        fc.push_str(&format!(
            ";[0:a]afade=t=out:ns={}:curve=tri[a0];[1:a]afade=t=in:ns={}:curve=tri[a1];\
             [a0][a1]amix=inputs=2:normalize=0:duration=longest[a]",
            tail.samples, head.samples
        ));
    }
    a.graph(fc);
    a.map("v", audio.then_some("a"));
    a.intermediate(audio, false, "2", &file);
    let step = FfmpegStep {
        args: a.0,
        expected_duration: Duration::from_micros(rate.micros(dk)),
        remove_after: vec![tail.file, head.file],
        label,
    };
    let seg = Segment {
        file,
        frames: dk,
        samples: tail.samples.max(head.samples),
    };
    (step, seg)
}

/// Where each clip of a joined edit lies on the output timeline, in frames: clip `i` covers
/// frames `start[i]..end[i]` and overlaps the previous clip by `end[i-1] - start[i]` frames
/// (its dissolve). The positions are the exact times (sum of the clip lengths so far minus
/// one dissolve per join) rounded once, so the total length is exact to a frame however many
/// clips there are, instead of losing a rounding error per join.
struct Timeline {
    start: Vec<u64>,
    end: Vec<u64>,
}

impl Rate {
    /// Frame number at `ms` milliseconds on a timeline, rounded to nearest (halves up).
    fn frame_at(self, ms: u64) -> u64 {
        let (n, d) = (u128::from(self.n), u128::from(self.d));
        u64::try_from((u128::from(ms) * n * 2 + d * 1000) / (d * 2000)).unwrap_or(u64::MAX)
    }
}

/// The timeline of clips of `lens` ms joined with dissolves of `d` ms (0: plain cuts).
/// `None` if a clip is not longer than the dissolve (validate_plan rejects that).
fn timeline(rate: Rate, lens: &[u64], d: u64) -> Option<Timeline> {
    let (mut start, mut end) = (Vec::new(), Vec::new());
    let mut t = 0u64;
    for (i, &len) in lens.iter().enumerate() {
        if i > 0 {
            t = t.checked_sub(d)?;
        }
        start.push(rate.frame_at(t));
        t = t.checked_add(len)?;
        end.push(rate.frame_at(t));
    }
    Some(Timeline { start, end })
}

/// The frame timeline of a joined edit, checked: every clip has at least one frame and room
/// for its dissolves. The same check runs in [`validate_plan`] once the frame rate is known,
/// so a plan it accepts always builds.
fn joined_timeline(
    plan: &EditPlan,
    ranges: &[TimeRange],
    rate: Rate,
) -> Result<Timeline, CoreError> {
    let lens: Vec<u64> = ranges
        .iter()
        .map(|r| to_millis(r.end).saturating_sub(to_millis(r.start)))
        .collect();
    let d = plan.transitions.duration;
    let d_ms = if plan.transitions.between {
        to_millis(d)
    } else {
        0
    };
    let bad = |m: String| CoreError::BadPlan(m);
    let tl = timeline(rate, &lens, d_ms)
        .ok_or_else(|| bad("A clip is not longer than the dissolve.".into()))?;
    let n = ranges.len();
    for (i, r) in ranges.iter().enumerate() {
        let k = tl.end[i] - tl.start[i];
        let head = if i > 0 {
            tl.end[i - 1].saturating_sub(tl.start[i])
        } else {
            0
        };
        let tail = if i + 1 < n {
            tl.end[i].saturating_sub(tl.start[i + 1])
        } else {
            0
        };
        let fps = rate.n as f64 / rate.d as f64;
        if k == 0 {
            return Err(bad(format!(
                "{} is shorter than one frame of this video ({fps:.3} fps).",
                clip_label(i, r)
            )));
        }
        if head + tail > k {
            let ends = if i > 0 && i + 1 < n {
                "both ends"
            } else {
                "one end"
            };
            return Err(bad(format!(
                "{} is too short for a {} dissolve on {ends} at {fps:.3} fps.",
                clip_label(i, r),
                format_secs(d)
            )));
        }
    }
    Ok(tl)
}

/// Joined edit of two or more ranges, in passes that each decode at most two short inputs or
/// one long one and write one file, so memory stays flat however long and however many the
/// clips are:
///
/// 1. per clip: cut and normalise (frame rate, size, padding) its head (dissolve in), body
///    and tail (dissolve out), each in a pass of its own ([`Clip::piece`]);
/// 2. per dissolve, as soon as its head exists: `xfade` tail i with head i+1 into a
///    transition intermediate, then delete the tail and head (only bodies and transitions
///    stay on disk);
/// 3. final: the concat demuxer plays body 1, transition 1, body 2, ... one file at a time;
///    fades go on the whole timeline and the result is encoded once.
///
/// Frame and sample counts come from one [`timeline`]: a dissolve's tail and head have the
/// same number of frames and of samples, and the total is exact.
fn joined_job(
    clips: &[(PathBuf, TimeRange)],
    plan: &EditPlan,
    info: &MediaInfo,
    output: PathBuf,
    work_dir: &Path,
) -> Result<FfmpegJob, CoreError> {
    let ranges: Vec<TimeRange> = clips.iter().map(|c| c.1).collect();
    let ranges = ranges.as_slice();
    let audio = audio_of(info);
    let rate = Rate::new(valid_rate(info.fps).unwrap_or(FALLBACK_RATE));
    let d_ms = to_millis(plan.transitions.duration);
    let tl = joined_timeline(plan, ranges, rate)?;
    // Audio sample on the output timeline at the start of output frame `f`.
    let gs = |f: u64| rate.samples(f);
    let work = absolute(work_dir, "work folder")?.join(format!("clipcutter-edit-{}", random_tag()));
    let n = ranges.len();
    // Frames shared by clip i-1 and clip i (the dissolve before clip i); 0 for i = 0.
    let overlap = |i: usize| {
        if i == 0 {
            0
        } else {
            tl.end[i - 1].saturating_sub(tl.start[i])
        }
    };
    let mut prepare = Vec::new();
    let mut order: Vec<Segment> = Vec::new();
    // Tail of the previous clip, waiting for the head of this one.
    let mut pending_tail: Option<Segment> = None;
    for (i, r) in ranges.iter().enumerate() {
        let start = to_millis(r.start);
        let len = to_millis(r.end).saturating_sub(start);
        let (s0, k) = (tl.start[i], tl.end[i] - tl.start[i]);
        let head = overlap(i);
        let tail = if i + 1 < n { overlap(i + 1) } else { 0 };
        let clip = Clip {
            input: &clips[i].0,
            info,
            rate,
            audio,
            start_ms: start,
            len_ms: len,
            frames: k,
            s0,
        };
        let cut = format!("Cutting clip {} of {n}", i + 1);
        if head > 0 {
            let file = work.join(format!("clip{:02}-head.nut", i + 1));
            let (step, h) = clip.piece(0, head, false, "2", file, &cut);
            prepare.push(step);
            let Some(t) = pending_tail.take() else {
                unreachable!("a dissolve has a tail before it");
            };
            let file = work.join(format!("dissolve{i:02}.nut"));
            let label = format!("Making the dissolve between clips {i} and {}", i + 1);
            let (step, seg) = dissolve_step(rate, audio, t, h, file, label);
            prepare.push(step);
            order.push(seg);
        }
        if k - tail > head {
            let file = work.join(format!("clip{:02}-body.nut", i + 1));
            let (step, b) = clip.piece(head, k - tail, true, "4", file, &cut);
            prepare.push(step);
            order.push(b);
        }
        if tail > 0 {
            let file = work.join(format!("clip{:02}-tail.nut", i + 1));
            let (step, t) = clip.piece(k - tail, k, false, "2", file, &cut);
            prepare.push(step);
            pending_tail = Some(t);
        }
    }

    // Final pass: concat list (relative names, so the demuxer's safe mode accepts it).
    let mut list = String::from("ffconcat version 1.0\n");
    for s in &order {
        let name = s.file.file_name().unwrap_or_default().to_string_lossy();
        list.push_str(&format!(
            "file '{name}'\nduration {}\n",
            secs_us(rate.micros(s.frames))
        ));
    }
    let frames: u64 = order.iter().map(|s| s.frames).sum();
    let samples: u64 = order.iter().map(|s| s.samples).sum();
    debug_assert_eq!((frames, samples), (tl.end[n - 1], gs(tl.end[n - 1])));
    let ends = Ends {
        start: plan.transitions.fade_in,
        end: plan.transitions.fade_out,
    };
    let list_path = work.join("list.ffconcat");
    let mut a = Args::new();
    // Every segment has the same format; a change would restart the filters (and N), so make
    // it an error instead.
    a.extend(["-reinit_filter", "0", "-f", "concat", "-safe", "1"]);
    a.input(&list_path, None);
    // Video and audio in separate graphs: in one graph, ffmpeg buffered decoded video while
    // it waited for audio from the concatenated intermediates (memory grew by about 70 MB per
    // second of 1080p, 2.9 GB for a 40 s clip). Every intermediate has audio when the source
    // has, so the audio graph always gets samples.
    a.graph(format!(
        "[0:v]settb={}/{},setpts=N,fps={}{}[v]",
        rate.d,
        rate.n,
        rate.arg(),
        vfades(ends, frames, rate.frames(d_ms))
    ));
    if audio {
        a.graph(format!(
            "[0:a]asetpts=N/SR/TB{}[a]",
            fades("afade", ends, samples_us(samples), d_ms)
        ));
    }
    a.map("v", audio.then_some("a"));
    a.encode(audio);
    Ok(FfmpegJob {
        prepare,
        work: Some(work),
        files: vec![(list_path, list)],
        args: a.0,
        output,
        expected_duration: Duration::from_micros(rate.micros(frames)),
        label: "Joining the clips".into(),
    })
}

/// Disk space a list of jobs needs at most, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskUse {
    /// Intermediate files in the work folder (joined edits), at their peak.
    pub work: u64,
    /// Finished output files (all jobs' outputs stay).
    pub output: u64,
}

/// Re-encoded video (CRF 18 output, CRF 12/10 intermediates) is assumed to need this many
/// times the source's own byte rate (synthetic test sources measure about 0.6x and 0.9x;
/// YouTube's strongly compressed streams several times more). Too high a guess would refuse
/// jobs that fit, and a drive that still fills up gets a clear message naming it.
const OUTPUT_FACTOR: u64 = 2;
const WORK_FACTOR: u64 = 4;
/// Byte rates on top: the output's 192 kb/s AAC; intermediate audio (FLAC, at most PCM).
const OUTPUT_AUDIO_BPS: u64 = 24_000;
const WORK_AUDIO_BPS: u64 = 192_000;
/// Headroom per location (container overhead, file system rounding, the concat list).
const DISK_MARGIN: u64 = 64 * 1024 * 1024;

/// Conservative estimate of the disk space `jobs` need, from the source's size and length:
/// its byte rate times a factor, for each second written. A remux (`-c copy`) writes about
/// the source's own bytes.
pub fn estimate_disk_use(
    jobs: &[FfmpegJob],
    source_bytes: u64,
    source_duration: Duration,
) -> DiskUse {
    let src_ms = to_millis(source_duration).max(1);
    // Bytes in `d` of the source, times `factor`, plus `extra_bps` per second.
    let bytes = |d: Duration, factor: u64, extra_bps: u64| -> u64 {
        let ms = u128::from(to_millis(d));
        let v = ms * u128::from(source_bytes) * u128::from(factor) / u128::from(src_ms)
            + ms * u128::from(extra_bps) / 1000;
        u64::try_from(v).unwrap_or(u64::MAX)
    };
    let mut usage = DiskUse { work: 0, output: 0 };
    for j in jobs {
        let copy = j.args.windows(2).any(|w| w[0] == "-c" && w[1] == "copy");
        let out = if copy {
            bytes(j.expected_duration, 1, 0)
        } else {
            bytes(j.expected_duration, OUTPUT_FACTOR, OUTPUT_AUDIO_BPS)
        };
        usage.output = usage.output.saturating_add(out);
        // Peak in the work folder: every body and dissolve (the final timeline) plus the
        // piece being cut (at most one tail and one head wait for their dissolve, and are
        // deleted after it).
        let work = match j.prepare.iter().map(|s| s.expected_duration).max() {
            Some(longest) => bytes(
                j.expected_duration.saturating_add(longest),
                WORK_FACTOR,
                WORK_AUDIO_BPS,
            ),
            None => 0,
        };
        // Jobs run one after another and each removes its intermediates.
        usage.work = usage.work.max(work);
    }
    usage.output = usage.output.saturating_add(DISK_MARGIN);
    if usage.work > 0 {
        usage.work = usage.work.saturating_add(DISK_MARGIN);
    }
    usage
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Transitions;

    fn sec(v: f64) -> Duration {
        Duration::from_millis((v * 1000.0).round() as u64)
    }
    fn r(a: f64, b: f64) -> TimeRange {
        TimeRange {
            start: sec(a),
            end: sec(b),
        }
    }
    fn info(audio: bool) -> MediaInfo {
        MediaInfo {
            duration: sec(60.0),
            has_audio: audio,
            width: 320,
            height: 240,
            fps: (30, 1),
            sar: (1, 1),
            full_range: false,
            start: Duration::ZERO,
        }
    }
    fn plan(
        ranges: Vec<TimeRange>,
        mode: OutputMode,
        fi: bool,
        fo: bool,
        bw: bool,
        d: f64,
    ) -> EditPlan {
        EditPlan {
            ranges,
            mode,
            transitions: Transitions {
                fade_in: fi,
                fade_out: fo,
                between: bw,
                duration: sec(d),
            },
        }
    }
    fn args_str(j: &FfmpegJob) -> Vec<String> {
        j.args
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    }
    /// The value after `key`; for `-filter_complex`, every graph joined with `;`.
    fn arg_after(j: &FfmpegJob, key: &str) -> String {
        let a = args_str(j);
        let vals: Vec<String> = a
            .windows(2)
            .filter(|w| w[0] == key)
            .map(|w| w[1].clone())
            .collect();
        assert!(!vals.is_empty(), "no {key}");
        if key == "-filter_complex" {
            vals.join(";")
        } else {
            vals[0].clone()
        }
    }
    fn out_dir() -> PathBuf {
        std::env::temp_dir().join(format!("cc-core-plan-nonexistent-{}", std::process::id()))
    }
    fn input() -> PathBuf {
        out_dir().join("in.mp4")
    }

    #[test]
    fn offsets_math() {
        assert_eq!(
            xfade_offsets(&[3000, 3000, 3000], 500),
            Some((vec![2500, 5000], 8000))
        );
        assert_eq!(xfade_offsets(&[3000], 500), Some((vec![], 3000)));
        assert_eq!(xfade_offsets(&[], 500), None);
        assert_eq!(
            xfade_offsets(&[2000, 5000, 1000, 4000], 1000),
            Some((vec![1000, 5000, 5000], 9000))
        );
        assert_eq!(
            xfade_offsets(&[10_000, 10_000], 0),
            Some((vec![10_000], 20_000))
        );
        assert_eq!(xfade_offsets(&[400, 3000], 500), None);
    }

    #[test]
    fn validate_ok() {
        let p = plan(
            vec![r(0.0, 3.0), r(10.0, 13.0), r(20.0, 23.0)],
            OutputMode::Joined,
            true,
            true,
            true,
            0.5,
        );
        validate_plan(&p, &info(true)).unwrap();
        // Transitions off: duration ignored.
        let p = plan(
            vec![r(0.0, 0.1)],
            OutputMode::Separate,
            false,
            false,
            true,
            0.0,
        );
        validate_plan(&p, &info(true)).unwrap();
        // Between ignored in Separate mode, so short clips are fine with it.
        let p = plan(
            vec![r(0.0, 0.5), r(1.0, 1.5)],
            OutputMode::Separate,
            false,
            false,
            true,
            1.0,
        );
        validate_plan(&p, &info(true)).unwrap();
        let p = plan(vec![], OutputMode::Joined, false, false, false, 0.0);
        validate_plan(&p, &info(true)).unwrap();
    }

    #[test]
    fn validate_limits() {
        let i = info(true);
        let many: Vec<_> = (0..51).map(|k| r(k as f64, k as f64 + 0.5)).collect();
        let e = validate_plan(
            &plan(many, OutputMode::Separate, false, false, false, 1.0),
            &i,
        )
        .unwrap_err();
        assert!(e.to_string().contains("at most 50"), "{e}");
        let e = validate_plan(
            &plan(
                vec![r(5.0, 5.05)],
                OutputMode::Separate,
                false,
                false,
                false,
                1.0,
            ),
            &i,
        )
        .unwrap_err();
        assert!(
            e.to_string()
                .contains("Clip 1 (0:05 - 0:05.050) is shorter than 0.1 s"),
            "{e}"
        );
        let e = validate_plan(
            &plan(
                vec![r(5.0, 4.0)],
                OutputMode::Separate,
                false,
                false,
                false,
                1.0,
            ),
            &i,
        )
        .unwrap_err();
        assert!(e.to_string().contains("end is not after start"), "{e}");
        let e = validate_plan(
            &plan(
                vec![r(50.0, 61.0)],
                OutputMode::Separate,
                false,
                false,
                false,
                1.0,
            ),
            &i,
        )
        .unwrap_err();
        assert!(
            e.to_string()
                .contains("ends after the end of the video (1:00)"),
            "{e}"
        );
        for d in [0.05, 5.01, 0.0] {
            let e = validate_plan(
                &plan(
                    vec![r(0.0, 30.0)],
                    OutputMode::Separate,
                    true,
                    false,
                    false,
                    d,
                ),
                &i,
            )
            .unwrap_err();
            assert!(e.to_string().contains("between 0.1 and 5 s"), "{e}");
        }
        for d in [0.1, 5.0] {
            validate_plan(
                &plan(
                    vec![r(0.0, 30.0)],
                    OutputMode::Separate,
                    true,
                    true,
                    false,
                    d,
                ),
                &i,
            )
            .unwrap();
        }
        let mut zero = info(true);
        zero.duration = Duration::ZERO;
        assert!(validate_plan(
            &plan(vec![], OutputMode::Separate, false, false, false, 1.0),
            &zero
        )
        .is_err());
    }

    #[test]
    fn validate_dissolve_vs_clip_length() {
        let i = info(true);
        // Middle clip has dissolves on both ends: needs > 2 s for d = 1 s.
        let p = plan(
            vec![r(0.0, 5.0), r(10.0, 12.0), r(20.0, 25.0)],
            OutputMode::Joined,
            false,
            false,
            true,
            1.0,
        );
        let e = validate_plan(&p, &i).unwrap_err().to_string();
        assert!(e.starts_with("Clip 2 (0:10 - 0:12) is 2 s long"), "{e}");
        // First clip: only one end (no fade in) -> needs > d.
        let p = plan(
            vec![r(0.0, 1.5), r(10.0, 15.0)],
            OutputMode::Joined,
            false,
            false,
            true,
            1.0,
        );
        validate_plan(&p, &i).unwrap();
        let p = plan(
            vec![r(0.0, 1.0), r(10.0, 15.0)],
            OutputMode::Joined,
            false,
            false,
            true,
            1.0,
        );
        assert!(validate_plan(&p, &i)
            .unwrap_err()
            .to_string()
            .contains("Clip 1"));
        // Same first clip with fade in: both ends.
        let p = plan(
            vec![r(0.0, 1.5), r(10.0, 15.0)],
            OutputMode::Joined,
            true,
            false,
            true,
            1.0,
        );
        assert!(validate_plan(&p, &i)
            .unwrap_err()
            .to_string()
            .contains("Clip 1"));
        // Separate: fades on both ends of each clip.
        let p = plan(
            vec![r(0.0, 5.0), r(10.0, 12.0)],
            OutputMode::Separate,
            true,
            true,
            false,
            1.0,
        );
        assert!(validate_plan(&p, &i)
            .unwrap_err()
            .to_string()
            .contains("Clip 2"));
        let p = plan(
            vec![r(0.0, 5.0), r(10.0, 12.0)],
            OutputMode::Separate,
            true,
            false,
            false,
            1.0,
        );
        validate_plan(&p, &i).unwrap();
        // Whole video with fades.
        let mut short = info(true);
        short.duration = sec(1.0);
        let e = validate_plan(
            &plan(vec![], OutputMode::Separate, true, true, false, 0.5),
            &short,
        )
        .unwrap_err();
        assert!(e.to_string().starts_with("The video is 1 s long"), "{e}");
    }

    fn work() -> PathBuf {
        out_dir().join("work")
    }
    fn bj(stem: &str, p: &EditPlan, i: &MediaInfo) -> Result<Vec<FfmpegJob>, CoreError> {
        build_jobs(&input(), &out_dir(), stem, p, i, &work())
    }

    #[test]
    fn steps_are_labelled_in_plain_words() {
        let i = info(true);
        let three = vec![r(0.0, 3.0), r(5.0, 8.0), r(10.0, 13.0)];
        let sep = bj(
            "t",
            &plan(
                three.clone(),
                OutputMode::Separate,
                false,
                false,
                false,
                0.5,
            ),
            &i,
        )
        .unwrap();
        let labels: Vec<&str> = sep.iter().map(|j| j.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Cutting clip 1 of 3",
                "Cutting clip 2 of 3",
                "Cutting clip 3 of 3"
            ]
        );
        let joined = bj(
            "t",
            &plan(three, OutputMode::Joined, true, true, true, 0.5),
            &i,
        )
        .unwrap();
        assert_eq!(joined[0].label, "Joining the clips");
        let mut steps: Vec<&str> = joined[0].prepare.iter().map(|s| s.label.as_str()).collect();
        steps.dedup();
        assert_eq!(
            steps,
            [
                "Cutting clip 1 of 3",
                "Cutting clip 2 of 3",
                "Making the dissolve between clips 1 and 2",
                "Cutting clip 2 of 3",
                "Cutting clip 3 of 3",
                "Making the dissolve between clips 2 and 3",
                "Cutting clip 3 of 3",
            ]
        );
        let whole = bj(
            "t",
            &plan(vec![], OutputMode::Separate, false, false, false, 0.5),
            &i,
        )
        .unwrap();
        assert_eq!(whole[0].label, "Saving the whole video");
        let one = bj(
            "t",
            &plan(
                vec![r(1.0, 2.0)],
                OutputMode::Joined,
                false,
                false,
                true,
                0.5,
            ),
            &i,
        )
        .unwrap();
        assert_eq!(one[0].label, "Cutting the clip");
    }

    #[test]
    fn rate_math() {
        let r30 = Rate::new((30, 1));
        assert_eq!(r30.frames(3000), 90);
        assert_eq!(r30.frames(500), 15);
        assert_eq!(r30.frames(10), 1, "at least one frame");
        assert_eq!(r30.samples(15), 24_000);
        assert_eq!(r30.micros(15), 500_000);
        let ntsc = Rate::new((30000, 1001));
        assert_eq!(ntsc.frames(3000), 90);
        assert_eq!(ntsc.samples(1), 1602); // 1601.6
        assert_eq!(ntsc.micros(30000), 1_001_000_000);
        let pal = Rate::new((25, 1));
        assert_eq!(pal.frames(500), 13); // 12.5 rounds up
        assert_eq!(valid_rate((30, 1)), Some((30, 1)));
        assert_eq!(valid_rate((240, 1)), Some((240, 1)));
        assert_eq!(valid_rate((241, 1)), None);
        assert_eq!(valid_rate((1, 2)), None);
        assert_eq!(valid_rate((0, 1)), None);
        assert_eq!(valid_rate((u32::MAX, 1)), None);
        assert_eq!(valid_rate((1, 0)), None);
    }

    #[test]
    fn whole_video_remux() {
        let jobs = bj(
            "My: Title",
            &plan(vec![], OutputMode::Separate, false, false, true, 1.0),
            &info(true),
        )
        .unwrap();
        assert_eq!(jobs.len(), 1);
        let j = &jobs[0];
        assert_eq!(j.output, out_dir().join("My Title.mp4"));
        assert_eq!(j.expected_duration, sec(60.0));
        assert!(j.prepare.is_empty() && j.work.is_none());
        let a = args_str(j);
        assert_eq!(arg_after(j, "-c"), "copy");
        assert!(!a.contains(&"-filter_complex".to_string()));
        assert!(a.windows(2).any(|w| w == ["-map", "0:a:0"]));
        let jobs = bj(
            "t",
            &plan(vec![], OutputMode::Joined, false, false, false, 1.0),
            &info(false),
        )
        .unwrap();
        assert!(!args_str(&jobs[0]).iter().any(|x| x.contains("0:a")));
    }

    #[test]
    fn common_flags_and_safety() {
        let p = plan(
            vec![r(1.0, 4.0)],
            OutputMode::Separate,
            false,
            false,
            false,
            1.0,
        );
        let j = &bj("t", &p, &info(true)).unwrap()[0];
        let a = args_str(j);
        for f in ["-nostdin", "-hide_banner", "-nostats"] {
            assert!(a.contains(&f.to_string()), "{f}");
        }
        // The output (a temp file) and -y are added by run_ffmpeg, never here.
        assert!(!a.contains(&"-y".to_string()));
        assert!(!a
            .iter()
            .any(|x| x.ends_with(".mp4") && x != &input().to_string_lossy()));
        assert_eq!(arg_after(j, "-progress"), "pipe:1");
        assert_eq!(arg_after(j, "-i"), input().to_string_lossy());
        assert!(Path::new(&arg_after(j, "-i")).is_absolute());
        for (k, v) in [
            ("-c:v", "libx264"),
            ("-preset", "veryfast"),
            ("-crf", "18"),
            ("-pix_fmt", "yuv420p"),
            ("-c:a", "aac"),
            ("-b:a", "192k"),
            ("-movflags", "+faststart"),
        ] {
            assert_eq!(arg_after(j, k), v);
        }
        // Relative paths are made absolute (never start with '-').
        let j = &build_jobs(
            Path::new("-evil.mp4"),
            Path::new("-out"),
            "t",
            &p,
            &info(true),
            Path::new("-work"),
        )
        .unwrap()[0];
        assert!(Path::new(&arg_after(j, "-i")).is_absolute());
        assert!(j.output.is_absolute());
    }

    #[test]
    fn separate_with_fades_pads_both_streams() {
        let p = plan(
            vec![r(1.0, 4.0), r(10.5, 20.0)],
            OutputMode::Separate,
            true,
            true,
            true,
            0.5,
        );
        let jobs = bj("Title", &p, &info(true)).unwrap();
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].output, out_dir().join("Title - clip 01.mp4"));
        assert_eq!(jobs[1].output, out_dir().join("Title - clip 02.mp4"));
        assert_eq!(jobs[1].expected_duration, sec(9.5));
        assert_eq!(arg_after(&jobs[1], "-ss"), "10.500");
        assert_eq!(arg_after(&jobs[1], "-t"), "9.500");
        // 285 frames at 30 fps; fade out ends on the last frame (QA #6); audio 456000 samples.
        assert_eq!(
            arg_after(&jobs[1], "-filter_complex"),
            "[0:v]fps=30/1,format=yuv420p[src];color=c=black:s=320x240:r=30/1,format=yuv420p[bg];\
             [bg][src]overlay=eof_action=repeat:format=yuv420,setsar=sar=1/1:max=65535,trim=end_frame=285,setpts=N,fps=30/1,\
             fade=t=in:start_frame=0:nb_frames=15,fade=t=out:start_frame=269:nb_frames=15[v];\
             [0:a]aresample=48000:async=1:first_pts=0,apad,atrim=end_sample=456000,\
             afade=t=in:st=0:d=0.500,afade=t=out:st=9.000000:d=0.500[a]"
        );
        assert!(jobs
            .iter()
            .all(|j| j.prepare.is_empty() && j.work.is_none()));
        let a = args_str(&jobs[0]);
        assert!(a.windows(2).any(|w| w == ["-map", "[v]"]));
        assert!(a.windows(2).any(|w| w == ["-map", "[a]"]));
    }

    #[test]
    fn separate_unknown_rate_or_size() {
        let p = plan(
            vec![r(1.0, 4.0)],
            OutputMode::Separate,
            false,
            true,
            false,
            0.5,
        );
        let mut i = info(false);
        i.fps = (0, 1);
        let j = &bj("T", &p, &i).unwrap()[0];
        assert_eq!(
            arg_after(j, "-filter_complex"),
            "[0:v]format=yuv420p,trim=end=3.000,setpts=PTS-STARTPTS,fade=t=out:st=2.500000:d=0.500[v]"
        );
        let a = args_str(j);
        assert!(!a.iter().any(|x| x == "[a]" || x == "-c:a"));
        // Absurd rate (security L5): treated as unknown.
        i.fps = (100_000, 1);
        assert!(!arg_after(&bj("T", &p, &i).unwrap()[0], "-filter_complex").contains("fps="));
        // Unknown size: tpad clones the last frame instead of the black background, and the
        // size is padded to even from the frames themselves.
        let mut i = info(false);
        i.width = 0;
        let fc = arg_after(&bj("T", &p, &i).unwrap()[0], "-filter_complex");
        assert!(
            fc.starts_with(
                "[0:v]fps=30/1,format=yuv420p,pad=w=ceil(iw/2)*2:h=ceil(ih/2)*2,\
                 tpad=stop=-1:stop_mode=clone,trim=end_frame=90"
            ),
            "{fc}"
        );
    }

    #[test]
    fn joined_dissolves_in_passes() {
        let p = plan(
            vec![r(0.0, 3.0), r(5.0, 8.0), r(1.0, 4.0)],
            OutputMode::Joined,
            true,
            true,
            true,
            0.5,
        );
        let jobs = bj("T", &p, &info(true)).unwrap();
        assert_eq!(jobs.len(), 1);
        let j = &jobs[0];
        assert_eq!(j.output, out_dir().join("T - edit.mp4"));
        assert_eq!(j.expected_duration, sec(8.0));
        let work_sub = j.work.clone().unwrap();
        assert_eq!(work_sub.parent().unwrap(), work());
        // Per clip a pass per piece (head, body, tail: one decoder and one encoder each), and
        // each dissolve as soon as its head exists, so at most one tail and one head wait:
        // body 1, tail 1, head 2, dissolve 1, body 2, tail 2, head 3, dissolve 2, body 3.
        let strs = |a: &[OsString]| -> Vec<String> {
            a.iter().map(|s| s.to_string_lossy().into_owned()).collect()
        };
        let outs: Vec<String> = j
            .prepare
            .iter()
            .map(|s| {
                let a = strs(&s.args);
                let name = Path::new(a.last().unwrap()).file_name().unwrap();
                name.to_string_lossy().into_owned()
            })
            .collect();
        assert_eq!(
            outs,
            [
                "clip01-body.nut",
                "clip01-tail.nut",
                "clip02-head.nut",
                "dissolve01.nut",
                "clip02-body.nut",
                "clip02-tail.nut",
                "clip03-head.nut",
                "dissolve02.nut",
                "clip03-body.nut"
            ]
        );
        for s in &j.prepare {
            let a = strs(&s.args);
            assert!(a.iter().filter(|x| *x == "-i").count() <= 2);
            assert!(a.contains(&"-n".to_string()));
            assert!(a
                .iter()
                .filter(|x| x.ends_with(".nut"))
                .all(|x| x.starts_with(&*work_sub.to_string_lossy())));
            // One graph (a stream with no packets in range must not stall it), one output.
            assert_eq!(a.iter().filter(|x| *x == "-filter_complex").count(), 1);
            assert_eq!(a.iter().filter(|x| *x == "-f").count(), 1);
        }
        let graphs = |k: usize| -> Vec<String> {
            let a = strs(&j.prepare[k].args);
            let fc = &a[a.iter().position(|x| x == "-filter_complex").unwrap() + 1];
            fc.split(";[0:a]").map(str::to_string).collect()
        };
        let after = |k: usize, key: &str| -> String {
            let a = strs(&j.prepare[k].args);
            a[a.iter().position(|x| x == key).unwrap() + 1].clone()
        };
        // Body 2 (frames 15..75 of 90): from the clip's start, the head dropped; read up to
        // 0.2 s past its end.
        assert_eq!(
            (after(4, "-ss"), after(4, "-t")),
            ("5.000000".into(), "2.700000".into())
        );
        let g = graphs(4);
        assert!(
            g[0].ends_with(
                "trim=end_frame=75,setpts=N,fps=30/1,trim=start_frame=15,setpts=PTS-STARTPTS[v]"
            ),
            "{g:?}"
        );
        assert!(
            g[1].ends_with(
                "atrim=end_sample=120000,atrim=start_sample=24000,asetpts=PTS-STARTPTS[a]"
            ),
            "{g:?}"
        );
        // Tail 2 (frames 75..90): seeks to a whole frame 1 s before it (frame 45) instead of
        // decoding the clip again, and reads to the clip's end.
        assert_eq!(
            (after(5, "-ss"), after(5, "-t")),
            ("6.500000".into(), "1.500000".into())
        );
        let g = graphs(5);
        assert!(
            g[0].contains("trim=end_frame=45,setpts=N,fps=30/1,trim=start_frame=30,"),
            "{g:?}"
        );
        assert!(
            g[1].contains("atrim=end_sample=72000,atrim=start_sample=48000,"),
            "{g:?}"
        );
        // Head 2 (frames 0..15): only its own part of the clip (plus slack) is read.
        assert_eq!(
            (after(2, "-ss"), after(2, "-t")),
            ("5.000000".into(), "0.700000".into())
        );
        assert!(graphs(2)[0].contains("trim=end_frame=15,setpts=N,fps=30/1,trim=start_frame=0,"));
        // Dissolves put both inputs on the frame grid (a large intermediate's guessed rate
        // can be wrong) and probe the whole intermediate.
        let g = graphs(3);
        assert!(
            g[0].starts_with(
                "[0:v]fps=30/1,tpad=stop=2:stop_mode=clone[x0];\
                 [1:v]fps=30/1,tpad=stop=2:stop_mode=clone[x1];\
                 [x0][x1]xfade=transition=fade:duration=0.500000:offset=0,trim=end_frame=15"
            ),
            "{g:?}"
        );
        assert_eq!(after(3, "-probesize"), "2000000000");
        // Final pass: concat of body 1, dissolve 1, body 2, dissolve 2, body 3.
        assert_eq!(j.files.len(), 1);
        let (list_path, list) = &j.files[0];
        assert_eq!(list_path.parent().unwrap(), work_sub);
        assert_eq!(
            list,
            "ffconcat version 1.0\n\
             file 'clip01-body.nut'\nduration 2.500000\n\
             file 'dissolve01.nut'\nduration 0.500000\n\
             file 'clip02-body.nut'\nduration 2.000000\n\
             file 'dissolve02.nut'\nduration 0.500000\n\
             file 'clip03-body.nut'\nduration 2.500000\n"
        );
        assert_eq!(
            arg_after(j, "-filter_complex"),
            "[0:v]settb=1/30,setpts=N,fps=30/1,fade=t=in:start_frame=0:nb_frames=15,\
             fade=t=out:start_frame=224:nb_frames=15[v];\
             [0:a]asetpts=N/SR/TB,afade=t=in:st=0:d=0.500,afade=t=out:st=7.500000:d=0.500[a]"
        );
        // Final pass: video and audio in separate graphs (memory).
        assert_eq!(
            args_str(j)
                .iter()
                .filter(|x| *x == "-filter_complex")
                .count(),
            2
        );
        assert_eq!(arg_after(j, "-f"), "concat");
        assert_eq!(arg_after(j, "-safe"), "1");
        assert_eq!(arg_after(j, "-reinit_filter"), "0");
    }

    #[test]
    fn joined_concat_no_audio_no_fades() {
        let p = plan(
            vec![r(0.0, 3.0), r(5.0, 7.5)],
            OutputMode::Joined,
            false,
            false,
            false,
            0.5,
        );
        let mut i = info(false);
        i.fps = (30000, 1001);
        let j = &bj("T", &p, &i).unwrap()[0];
        // 90 + 75 frames at 29.97.
        assert_eq!(j.expected_duration, Duration::from_micros(5_505_500));
        assert_eq!(j.prepare.len(), 2);
        assert_eq!(
            arg_after(j, "-filter_complex"),
            "[0:v]settb=1001/30000,setpts=N,fps=30000/1001[v]"
        );
        assert!(j.files[0]
            .1
            .contains("file 'clip02-body.nut'\nduration 2.502500\n"));
        assert!(!args_str(j).iter().any(|x| x.contains("[a]")));
    }

    #[test]
    fn joined_unknown_rate_uses_30() {
        let p = plan(
            vec![r(0.0, 3.0), r(5.0, 7.5)],
            OutputMode::Joined,
            false,
            true,
            false,
            1.0,
        );
        let mut i = info(true);
        i.fps = (0, 1);
        let j = &bj("T", &p, &i).unwrap()[0];
        let fc = arg_after(j, "-filter_complex");
        assert!(
            fc.starts_with(
                "[0:v]settb=1/30,setpts=N,fps=30/1,fade=t=out:start_frame=134:nb_frames=30[v]"
            ),
            "{fc}"
        );
        assert!(
            fc.ends_with("[0:a]asetpts=N/SR/TB,afade=t=out:st=4.500000:d=1.000[a]"),
            "{fc}"
        );
    }

    #[test]
    fn joined_single_range_is_one_clip() {
        let p = plan(
            vec![r(2.0, 5.0)],
            OutputMode::Joined,
            true,
            false,
            true,
            0.5,
        );
        let j = &bj("T", &p, &info(true)).unwrap()[0];
        assert_eq!(j.output, out_dir().join("T - edit.mp4"));
        assert!(j.prepare.is_empty());
        assert!(!arg_after(j, "-filter_complex").contains("xfade"));
        assert_eq!(j.expected_duration, sec(3.0));
    }

    #[test]
    fn whole_video_with_fades_reencodes() {
        let p = plan(vec![], OutputMode::Joined, true, true, false, 1.0);
        let j = &bj("T", &p, &info(true)).unwrap()[0];
        assert_eq!(j.output, out_dir().join("T.mp4"));
        let fc = arg_after(j, "-filter_complex");
        assert!(
            fc.contains("fade=t=out:start_frame=1769:nb_frames=30"),
            "{fc}"
        );
        assert!(fc.contains("afade=t=out:st=59.000000:d=1.000"), "{fc}");
        assert_eq!(arg_after(j, "-c:v"), "libx264");
    }

    #[test]
    fn build_rejects_invalid_plan() {
        let p = plan(
            vec![r(0.0, 70.0)],
            OutputMode::Separate,
            false,
            false,
            false,
            1.0,
        );
        assert!(matches!(
            bj("T", &p, &info(true)),
            Err(CoreError::BadPlan(_))
        ));
    }

    #[test]
    fn end_slightly_past_duration_is_clamped() {
        // QA: YouTube's rounded duration can be up to 0.5 s longer than the file.
        let p = plan(
            vec![r(55.0, 60.4)],
            OutputMode::Separate,
            false,
            false,
            false,
            1.0,
        );
        let j = &bj("T", &p, &info(true)).unwrap()[0];
        assert_eq!(arg_after(j, "-t"), "5.000");
        assert_eq!(j.expected_duration, sec(5.0));
        let p = plan(
            vec![r(55.0, 60.501)],
            OutputMode::Separate,
            false,
            false,
            false,
            1.0,
        );
        assert!(validate_plan(&p, &info(true)).is_err());
        let p = plan(
            vec![r(59.95, 60.3)],
            OutputMode::Separate,
            false,
            false,
            false,
            1.0,
        );
        assert!(validate_plan(&p, &info(true))
            .unwrap_err()
            .to_string()
            .contains("shorter than 0.1 s"));
    }

    #[test]
    fn empty_stem_falls_back() {
        let p = plan(
            vec![r(0.0, 1.0)],
            OutputMode::Separate,
            false,
            false,
            false,
            1.0,
        );
        let j = &bj("///", &p, &info(true)).unwrap()[0];
        assert_eq!(j.output, out_dir().join("video - clip 01.mp4"));
    }

    fn many(n: usize) -> Vec<TimeRange> {
        (0..n)
            .map(|k| r(k as f64 * 6.0, k as f64 * 6.0 + 3.0))
            .collect()
    }

    /// QA: 50 ranges with dissolves lost ~1 s at 25 fps (one rounding per join). Now the
    /// total is the exact length rounded once: within one frame at every common rate.
    #[test]
    fn joined_length_exact_over_many_joins() {
        let p = plan(many(50), OutputMode::Joined, true, true, true, 0.5);
        let exact = 50.0 * 3.0 - 49.0 * 0.5; // 125.5 s
        for (fps, want_frames) in [
            ((24000, 1001), 3009),
            ((25, 1), 3138),
            ((30000, 1001), 3761),
            ((60, 1), 7530),
        ] {
            let mut i = info(true);
            i.duration = sec(400.0);
            i.fps = fps;
            let j = &bj("T", &p, &i).unwrap()[0];
            let rate = Rate::new(fps);
            assert_eq!(
                j.expected_duration,
                Duration::from_micros(rate.micros(want_frames))
            );
            let got = j.expected_duration.as_secs_f64();
            let frame = 1.0 / (fps.0 as f64 / fps.1 as f64);
            assert!((got - exact).abs() <= frame, "{fps:?}: {got} vs {exact}");
            // The concat list adds up to the same, and audio matches to the sample.
            let list = &j.files[0].1;
            let listed: f64 = list
                .lines()
                .filter_map(|l| l.strip_prefix("duration "))
                .map(|v| v.parse::<f64>().unwrap())
                .sum();
            assert!(
                (listed - got).abs() < 0.001 * 100.0 / 1000.0 + 1e-3,
                "{listed} {got}"
            );
            let fc = arg_after(j, "-filter_complex");
            let st = rate.samples(want_frames) * 1_000_000 / AUDIO_RATE - 500_000;
            assert!(
                fc.contains(&format!("afade=t=out:st={}:d=0.500", secs_us(st))),
                "{fps:?} {fc}"
            );
        }
    }

    #[test]
    fn timeline_rounds_positions_not_pieces() {
        let rate = Rate::new((25, 1));
        let t = timeline(rate, &[3000, 3000, 3000], 500).unwrap();
        // Exact positions 0, 2.5, 5.0 s; ends 3, 5.5, 8 s.
        assert_eq!(t.start, [0, 63, 125]);
        assert_eq!(t.end, [75, 138, 200]);
        // Dissolves of 12 and 13 frames alternate; the total is exact (8 s).
        assert_eq!((t.end[0] - t.start[1], t.end[1] - t.start[2]), (12, 13));
        assert!(timeline(rate, &[400, 3000], 500).is_none());
    }

    /// QA: a 0.21 s middle clip with 0.1 s dissolves at 25 fps passed validate_plan and then
    /// failed in the build. Both now use the same frame math: it builds.
    #[test]
    fn short_middle_clip_validates_and_builds() {
        let p = plan(
            vec![r(0.0, 5.0), r(10.0, 10.21), r(20.0, 25.0)],
            OutputMode::Joined,
            false,
            false,
            true,
            0.1,
        );
        let mut i = info(true);
        i.fps = (25, 1);
        validate_plan(&p, &i).unwrap();
        let j = &bj("T", &p, &i).unwrap()[0];
        // Body, tail; head, dissolve, tail (no body); head, dissolve, body.
        assert_eq!(j.prepare.len(), 8);
        // A clip shorter than a frame (1 fps source) is rejected up front, precisely.
        let p = plan(
            vec![r(0.0, 3.0), r(10.0, 10.25), r(20.0, 23.0)],
            OutputMode::Joined,
            false,
            false,
            true,
            0.1,
        );
        i.fps = (1, 1);
        let e = validate_plan(&p, &i).unwrap_err().to_string();
        assert_eq!(
            e,
            "Clip 2 (0:10 - 0:10.250) is shorter than one frame of this video (1.000 fps)."
        );
        assert!(bj("T", &p, &i).is_err());
        // Before the download the rate is unknown: only the time checks run.
        i.fps = (0, 1);
        validate_plan(&p, &i).unwrap();
    }

    #[test]
    fn joined_removes_heads_and_tails_after_their_dissolve() {
        let p = plan(
            vec![r(0.0, 3.0), r(5.0, 8.0), r(1.0, 4.0)],
            OutputMode::Joined,
            true,
            true,
            true,
            0.5,
        );
        let j = &bj("T", &p, &info(true)).unwrap()[0];
        let w = j.work.clone().unwrap();
        for (k, s) in j.prepare.iter().enumerate() {
            if k != 3 && k != 7 {
                assert!(s.remove_after.is_empty());
            }
        }
        assert_eq!(
            j.prepare[3].remove_after,
            [w.join("clip01-tail.nut"), w.join("clip02-head.nut")]
        );
        assert_eq!(
            j.prepare[7].remove_after,
            [w.join("clip02-tail.nut"), w.join("clip03-head.nut")]
        );
        // Lighter intermediates: bodies CRF 12 veryfast, the short pieces CRF 10 ultrafast;
        // lossless FLAC audio.
        for (k, s) in j.prepare.iter().enumerate() {
            let a: Vec<String> = s
                .args
                .iter()
                .map(|x| x.to_string_lossy().into_owned())
                .collect();
            let val = |key: &str| a[a.iter().position(|x| x == key).unwrap() + 1].clone();
            let body = [0, 4, 8].contains(&k);
            assert_eq!(val("-crf"), if body { "12" } else { "10" });
            assert_eq!(val("-preset"), if body { "veryfast" } else { "ultrafast" });
            assert_eq!(val("-c:a"), "flac");
        }
    }

    /// QA: 853x481 and 1919x1079 failed with "width not divisible by 2" in every re-encode.
    #[test]
    fn odd_sizes_become_even() {
        let p = plan(
            vec![r(1.0, 4.0)],
            OutputMode::Separate,
            true,
            true,
            false,
            0.5,
        );
        let mut i = info(false);
        (i.width, i.height) = (853, 481);
        let fc = arg_after(&bj("T", &p, &i).unwrap()[0], "-filter_complex");
        assert!(fc.contains("color=c=black:s=854x482:"), "{fc}");
        assert!(
            fc.contains("setsar=sar=1/1:max=65535,fillborders=right=1:bottom=1:mode=smear,trim="),
            "{fc}"
        );
        (i.width, i.height) = (1920, 1079);
        let fc = arg_after(&bj("T", &p, &i).unwrap()[0], "-filter_complex");
        assert!(fc.contains("s=1920x1080:") && fc.contains("fillborders=right=0:bottom=1"));
        // Unknown rate: pad to the known even size.
        (i.width, i.height, i.fps) = (853, 481, (0, 1));
        let fc = arg_after(&bj("T", &p, &i).unwrap()[0], "-filter_complex");
        assert!(
            fc.starts_with(
                "[0:v]format=yuv420p,pad=854:482,fillborders=right=1:bottom=1:mode=smear,trim="
            ),
            "{fc}"
        );
        // Joined passes use the same normalisation.
        let p = plan(
            vec![r(1.0, 4.0), r(6.0, 9.0)],
            OutputMode::Joined,
            false,
            false,
            true,
            0.5,
        );
        i.fps = (30, 1);
        let j = &bj("T", &p, &i).unwrap()[0];
        let a0: Vec<String> = j.prepare[0]
            .args
            .iter()
            .map(|x| x.to_string_lossy().into_owned())
            .collect();
        assert!(a0.iter().any(|x| x.contains("s=854x482:")), "{a0:?}");
    }

    /// QA: anamorphic video lost its aspect (SAR reset to 1:1 by the background overlay).
    #[test]
    fn anamorphic_keeps_sample_aspect() {
        let p = plan(
            vec![r(1.0, 4.0)],
            OutputMode::Separate,
            false,
            true,
            false,
            0.5,
        );
        let mut i = info(false);
        (i.width, i.height, i.sar) = (1440, 1080, (4, 3));
        let fc = arg_after(&bj("T", &p, &i).unwrap()[0], "-filter_complex");
        assert!(
            fc.contains("overlay=eof_action=repeat:format=yuv420,setsar=sar=4/3:max=65535,"),
            "{fc}"
        );
        i.sar = (0, 0);
        let fc = arg_after(&bj("T", &p, &i).unwrap()[0], "-filter_complex");
        assert!(fc.contains("setsar=sar=1/1:max=65535"), "{fc}");
        // QA's odd853x481 sample: an almost-square ratio is kept exactly, not rounded.
        i.sar = (7696, 7677);
        let fc = arg_after(&bj("T", &p, &i).unwrap()[0], "-filter_complex");
        assert!(fc.contains("setsar=sar=7696/7677:max=65535"), "{fc}");
    }

    /// QA: full-range input did not fade to black (last frame RGB 16,16,16).
    #[test]
    fn full_range_is_converted_to_limited() {
        let mut i = info(true);
        i.full_range = true;
        for p in [
            plan(
                vec![r(1.0, 4.0)],
                OutputMode::Separate,
                true,
                true,
                false,
                0.5,
            ),
            plan(vec![], OutputMode::Separate, true, true, false, 0.5),
        ] {
            let fc = arg_after(&bj("T", &p, &i).unwrap()[0], "-filter_complex");
            assert!(
                fc.starts_with("[0:v]fps=30/1,scale=in_range=pc:out_range=tv,format=yuv420p[src]"),
                "{fc}"
            );
        }
        let p = plan(
            vec![r(1.0, 4.0), r(6.0, 9.0)],
            OutputMode::Joined,
            true,
            true,
            true,
            0.5,
        );
        let j = &bj("T", &p, &i).unwrap()[0];
        let a0: Vec<String> = j.prepare[0]
            .args
            .iter()
            .map(|x| x.to_string_lossy().into_owned())
            .collect();
        assert!(a0
            .iter()
            .any(|x| x.contains("scale=in_range=pc:out_range=tv")));
    }

    #[test]
    fn samples_us_never_overflows() {
        assert_eq!(samples_us(48_000), 1_000_000);
        assert_eq!(samples_us(u64::MAX), u64::MAX, "saturates");
        assert_eq!(
            samples_us(48_000 * 1_000_000_000_000),
            1_000_000_000_000_000_000
        );
        assert!(samples_us(u64::MAX / 1000) > 0);
    }

    #[test]
    fn disk_use_estimate() {
        const MB: u64 = 1024 * 1024;
        let i = info(true); // 60 s
        let src = 60 * MB; // 1 MB/s
                           // Separate: 3 s + 9.5 s re-encoded at 2x the source rate plus AAC; no work files.
        let p = plan(
            vec![r(1.0, 4.0), r(10.5, 20.0)],
            OutputMode::Separate,
            true,
            true,
            false,
            0.5,
        );
        let u = estimate_disk_use(&bj("T", &p, &i).unwrap(), src, i.duration);
        assert_eq!(u.work, 0);
        assert_eq!(u.output, 125 * 2 * MB / 10 + 12_500 * 24 + DISK_MARGIN);
        // Whole-video remux: about the source size.
        let p = plan(vec![], OutputMode::Separate, false, false, false, 0.5);
        let u = estimate_disk_use(&bj("T", &p, &i).unwrap(), src, i.duration);
        assert_eq!(u.output, src + DISK_MARGIN);
        // Joined: the final timeline (5 x 3 - 4 x 0.5 = 13 s) plus the longest piece (2.5 s),
        // at 4x the source rate plus FLAC/PCM audio.
        let p = plan(many(5), OutputMode::Joined, false, false, true, 0.5);
        let u = estimate_disk_use(&bj("T", &p, &i).unwrap(), src, i.duration);
        assert_eq!(u.work, 62 * MB + 15_500 * 192 + DISK_MARGIN);
        assert!(u.output > 13 * 2 * MB, "{u:?}");
    }

    /// Every (-ss seconds, -i file) pair of a step's arguments.
    fn seeks(args: &[OsString]) -> Vec<(f64, String)> {
        let a: Vec<String> = args
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        let mut out = Vec::new();
        for (k, w) in a.windows(2).enumerate() {
            if w[0] == "-ss" {
                let file = a[k..]
                    .windows(2)
                    .find(|x| x[0] == "-i")
                    .map(|x| x[1].clone())
                    .unwrap();
                out.push((w[1].parse::<f64>().unwrap(), file));
            }
        }
        out
    }

    fn all_seeks(jobs: &[FfmpegJob]) -> Vec<(f64, String)> {
        jobs.iter()
            .flat_map(|j| {
                j.prepare
                    .iter()
                    .map(|s| s.args.clone())
                    .chain(std::iter::once(j.args.clone()))
            })
            .flat_map(|a| seeks(&a))
            .collect()
    }

    /// Clips cut from section files: the same jobs as from the whole video, except that each
    /// clip is read from its own file at its time minus the file's offset.
    #[test]
    fn clips_from_sections_seek_inside_their_file() {
        let i = info(true);
        let ranges = vec![r(30.0, 33.0), r(2.0, 5.5), r(31.0, 33.5)];
        let part = |n: u32| out_dir().join(format!("AAAAAAAAAAA.{n}.mp4"));
        // Sections 0-10.5 and 25-38: clips 1 and 3 are in the second one.
        let offsets = [25.0, 0.0, 25.0];
        let sources: Vec<ClipSource> = offsets
            .iter()
            .map(|&o| ClipSource {
                input: part(o as u32),
                offset: sec(o),
            })
            .collect();
        for (mode, between) in [
            (OutputMode::Separate, false),
            (OutputMode::Joined, false),
            (OutputMode::Joined, true),
        ] {
            let p = plan(ranges.clone(), mode, true, true, between, 0.5);
            let whole = bj("t", &p, &i).unwrap();
            let parts =
                build_jobs_from_sources(&sources, &out_dir(), "t", &p, &i, &work()).unwrap();
            assert_eq!(whole.len(), parts.len());
            let (a, b) = (all_seeks(&whole), all_seeks(&parts));
            assert_eq!(a.len(), b.len());
            assert!(!a.is_empty());
            // Pieces follow the clips in order; find each piece's clip by its seek.
            for ((t_whole, f_whole), (t_part, f_part)) in a.iter().zip(&b) {
                assert_eq!(f_whole, &input().to_string_lossy());
                let k = (0..ranges.len())
                    .find(|&k| {
                        let o = offsets[k];
                        let s = ranges[k].start.as_secs_f64();
                        f_part == &part(o as u32).to_string_lossy()
                            && (t_whole - o - t_part).abs() < 1e-6
                            && *t_whole >= s - 1.0 - 1e-6
                            && *t_whole <= ranges[k].end.as_secs_f64()
                    })
                    .unwrap_or_else(|| panic!("{mode:?}: {t_whole} {t_part} {f_part}"));
                assert!(*t_part >= 0.0, "clip {k}");
            }
            // Everything else is the same.
            let strip = |args: &[OsString]| {
                let mut v: Vec<String> = args
                    .iter()
                    .map(|s| s.to_string_lossy().into_owned())
                    .collect();
                v.retain(|x| {
                    !x.ends_with(".mp4")
                        && !x.contains("clipcutter-edit-")
                        && x.parse::<f64>().is_err()
                });
                v
            };
            for (x, y) in whole.iter().zip(&parts) {
                assert_eq!(strip(&x.args), strip(&y.args));
                assert_eq!(x.prepare.len(), y.prepare.len());
                for (sx, sy) in x.prepare.iter().zip(&y.prepare) {
                    assert_eq!(strip(&sx.args), strip(&sy.args));
                    assert_eq!(sx.expected_duration, sy.expected_duration);
                }
                assert_eq!(x.expected_duration, y.expected_duration);
                assert_eq!(x.label, y.label);
            }
        }
    }

    #[test]
    fn clips_from_sections_are_checked() {
        let i = info(true);
        let p = plan(
            vec![r(3.0, 5.0)],
            OutputMode::Separate,
            false,
            false,
            false,
            0.5,
        );
        let src = |o: f64| ClipSource {
            input: input(),
            offset: sec(o),
        };
        // A clip before its file's start is refused (it would be cut from the wrong time).
        let e = build_jobs_from_sources(&[src(3.5)], &out_dir(), "t", &p, &i, &work()).unwrap_err();
        assert!(
            e.to_string().contains("starts before the downloaded part"),
            "{e}"
        );
        // One source per clip.
        assert!(build_jobs_from_sources(&[], &out_dir(), "t", &p, &i, &work()).is_err());
        let none = plan(vec![], OutputMode::Separate, false, false, false, 0.5);
        assert!(build_jobs_from_sources(&[], &out_dir(), "t", &none, &i, &work()).is_err());
        // The clip starts exactly at the file's start: seek 0 into that file.
        let j = build_jobs_from_sources(&[src(3.0)], &out_dir(), "t", &p, &i, &work()).unwrap();
        assert_eq!(arg_after(&j[0], "-ss"), "0.000");
        assert_eq!(arg_after(&j[0], "-t"), "2.000");
    }
}
