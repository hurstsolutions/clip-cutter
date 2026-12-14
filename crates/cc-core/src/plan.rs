//! Edit plan validation and ffmpeg argument building (DESIGN.md "Output modes and transitions").
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::names::{sanitize_file_stem, unique_output_path};
use crate::timecode::{format_secs, format_timecode, secs_arg_ms, to_millis};
use crate::{
    CoreError, EditPlan, FfmpegJob, MediaInfo, OutputMode, TimeRange, MAX_DISSOLVE, MAX_RANGES,
    MIN_DISSOLVE, MIN_RANGE,
};

/// Which ends of a clip receive a fade or dissolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ends {
    start: bool,
    end: bool,
}

/// The clips a plan produces, in output order. No ranges means the whole video.
fn effective_ranges(plan: &EditPlan, info: &MediaInfo) -> Vec<TimeRange> {
    if plan.ranges.is_empty() {
        vec![TimeRange {
            start: Duration::ZERO,
            end: info.duration,
        }]
    } else {
        plan.ranges.clone()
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
        if r.end <= r.start {
            return bad(format!("{}: end is not after start.", clip_label(i, r)));
        }
        if r.end - r.start < MIN_RANGE {
            return bad(format!("{} is shorter than 0.1 s.", clip_label(i, r)));
        }
        if r.end > info.duration {
            return bad(format!(
                "{} ends after the end of the video ({}).",
                clip_label(i, r),
                format_timecode(info.duration)
            ));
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
            let who = if plan.ranges.is_empty() {
                "The video".to_string()
            } else {
                clip_label(i, r)
            };
            if ends.start && ends.end && d * 2 >= len {
                return bad(format!(
                    "{who} is {} long; a {} fade/dissolve on both ends needs it to be longer than {}.",
                    format_secs(len),
                    format_secs(d),
                    format_secs(d * 2)
                ));
            }
            if (ends.start || ends.end) && d >= len {
                return bad(format!(
                    "{who} is {} long; it must be longer than the {} fade/dissolve.",
                    format_secs(len),
                    format_secs(d)
                ));
            }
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

struct Args(Vec<OsString>);

impl Args {
    fn new() -> Self {
        let mut a = Args(Vec::new());
        // -n: never overwrite. Progress goes to stdout as key=value lines.
        a.extend(["-nostdin", "-hide_banner", "-nostats", "-loglevel", "error"]);
        a.extend(["-progress", "pipe:1", "-n"]);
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
    fn encode(&mut self, has_audio: bool, output: &Path) {
        self.extend([
            "-c:v", "libx264", "-preset", "veryfast", "-crf", "18", "-pix_fmt", "yuv420p",
        ]);
        if has_audio {
            self.extend(["-c:a", "aac", "-b:a", "192k"]);
        }
        self.extend(["-movflags", "+faststart"]);
        self.push(output.as_os_str());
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

/// Build the ffmpeg jobs for a plan. Output paths are made unique at build time.
pub fn build_jobs(
    input: &Path,
    out_dir: &Path,
    stem: &str,
    plan: &EditPlan,
    info: &MediaInfo,
) -> Result<Vec<FfmpegJob>, CoreError> {
    validate_plan(plan, info)?;
    let input = absolute(input, "input")?;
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
    let d_ms = to_millis(plan.transitions.duration);
    let audio = info.has_audio;

    // No ranges: whole video, remuxed unless fades are on.
    if plan.ranges.is_empty() && !plan.transitions.fade_in && !plan.transitions.fade_out {
        let output = output_for(stem.clone());
        let mut a = Args::new();
        a.input(&input, None);
        a.extend(["-map", "0:v:0"]);
        if audio {
            a.extend(["-map", "0:a:0"]);
        }
        a.extend(["-c", "copy", "-movflags", "+faststart"]);
        a.push(output.as_os_str());
        return Ok(vec![FfmpegJob {
            args: a.0,
            output,
            expected_duration: info.duration,
        }]);
    }

    let ranges = effective_ranges(plan, info);
    if plan.mode == OutputMode::Separate || ranges.len() == 1 {
        let n = ranges.len();
        let mut jobs = Vec::with_capacity(n);
        for (i, r) in ranges.iter().enumerate() {
            let start = to_millis(r.start);
            let len = to_millis(r.end).saturating_sub(start);
            let ends = clip_ends(plan, i, n);
            let name = if plan.ranges.is_empty() {
                stem.clone()
            } else if plan.mode == OutputMode::Joined {
                format!("{stem} - edit")
            } else {
                format!("{stem} - clip {:02}", i + 1)
            };
            let output = output_for(name);
            let mut a = Args::new();
            a.input(&input, Some((start, len)));
            let mut fc = format!("[0:v]{}", trim_video(len, None));
            fc.push_str(&fades("fade", ends, len, d_ms));
            fc.push_str("[v]");
            if audio {
                fc.push_str(&format!(";[0:a]{}", trim_audio(len, false)));
                fc.push_str(&fades("afade", ends, len, d_ms));
                fc.push_str("[a]");
            }
            a.push("-filter_complex");
            a.push(fc);
            map_outputs(&mut a, audio);
            a.encode(audio, &output);
            jobs.push(FfmpegJob {
                args: a.0,
                output,
                expected_duration: Duration::from_millis(len),
            });
        }
        return Ok(jobs);
    }

    // Joined, two or more ranges. One input per range (fast input seeking, and no frame
    // buffering when ranges are out of order), each trimmed and normalised.
    let output = output_for(format!("{stem} - edit"));
    let lens: Vec<u64> = ranges
        .iter()
        .map(|r| to_millis(r.end).saturating_sub(to_millis(r.start)))
        .collect();
    let mut a = Args::new();
    for (r, &len) in ranges.iter().zip(&lens) {
        a.input(&input, Some((to_millis(r.start), len)));
    }
    let fps = (info.fps.0 > 0 && info.fps.1 > 0).then_some(info.fps);
    let mut parts = Vec::new();
    for (i, &len) in lens.iter().enumerate() {
        parts.push(format!("[{i}:v]{}[v{i}]", trim_video(len, Some(fps))));
        if audio {
            parts.push(format!("[{i}:a]{}[a{i}]", trim_audio(len, true)));
        }
    }
    let total;
    if plan.transitions.between {
        let (offsets, t) = xfade_offsets(&lens, d_ms)
            .ok_or_else(|| CoreError::BadPlan("Clips are too short for the dissolve.".into()))?;
        total = t;
        let d = secs_arg_ms(d_ms);
        let (mut pv, mut pa) = ("v0".to_string(), "a0".to_string());
        for (k, off) in offsets.iter().enumerate() {
            let i = k + 1;
            let (ov, oa) = (format!("vx{i}"), format!("ax{i}"));
            parts.push(format!(
                "[{pv}][v{i}]xfade=transition=fade:duration={d}:offset={}[{ov}]",
                secs_arg_ms(*off)
            ));
            if audio {
                parts.push(format!("[{pa}][a{i}]acrossfade=d={d}:c1=tri:c2=tri[{oa}]"));
            }
            (pv, pa) = (ov, oa);
        }
        parts.push(format!(
            "[{pv}]{}[v]",
            final_fades("fade", plan, total, d_ms)
        ));
        if audio {
            parts.push(format!(
                "[{pa}]{}[a]",
                final_fades("afade", plan, total, d_ms)
            ));
        }
    } else {
        total = lens.iter().sum();
        let inputs: String = (0..lens.len())
            .map(|i| {
                if audio {
                    format!("[v{i}][a{i}]")
                } else {
                    format!("[v{i}]")
                }
            })
            .collect();
        let a_flag = u8::from(audio);
        parts.push(format!(
            "{inputs}concat=n={}:v=1:a={a_flag}[vc]{}",
            lens.len(),
            if audio { "[ac]" } else { "" }
        ));
        parts.push(format!("[vc]{}[v]", final_fades("fade", plan, total, d_ms)));
        if audio {
            parts.push(format!(
                "[ac]{}[a]",
                final_fades("afade", plan, total, d_ms)
            ));
        }
    }
    a.push("-filter_complex");
    a.push(parts.join(";"));
    map_outputs(&mut a, audio);
    a.encode(audio, &output);
    Ok(vec![FfmpegJob {
        args: a.0,
        output,
        expected_duration: Duration::from_millis(total),
    }])
}

fn map_outputs(a: &mut Args, audio: bool) {
    a.extend(["-map", "[v]"]);
    if audio {
        a.extend(["-map", "[a]"]);
    }
}

/// `fps`: `None` for separate clips (keep source timing), `Some(rate)` when joining.
/// Joined segments are padded (last frame cloned) and cut again to exactly `len`:
/// a range ending at `end` can be longer than the video stream when the audio
/// is longer (the container duration is the longer stream), and xfade offsets
/// assume every segment has its full length.
fn trim_video(len: u64, fps: Option<Option<(u32, u32)>>) -> String {
    let l = secs_arg_ms(len);
    let mut s = format!("trim=duration={l},setpts=PTS-STARTPTS");
    if let Some(rate) = fps {
        if let Some((n, d)) = rate {
            s.push_str(&format!(",fps={n}/{d}"));
        }
        // Pad and cut before settb, in the frame-rate time base, so the cut is frame exact.
        s.push_str(&format!(
            ",tpad=stop=-1:stop_mode=clone,trim=duration={l},settb=AVTB,format=yuv420p"
        ));
    }
    s
}

/// `pad`: when joining, pad with silence and cut again to exactly `len` (see [`trim_video`]).
fn trim_audio(len: u64, pad: bool) -> String {
    let l = secs_arg_ms(len);
    let mut s = format!("atrim=duration={l},asetpts=PTS-STARTPTS");
    if pad {
        s.push_str(&format!(",apad,atrim=duration={l}"));
    }
    s
}

/// `,fade=t=in:st=0:d=D,fade=t=out:st=L-D:d=D` (or `afade`) for the ends that need it.
fn fades(filter: &str, ends: Ends, len: u64, d: u64) -> String {
    let mut s = String::new();
    let ds = secs_arg_ms(d);
    if ends.start {
        s.push_str(&format!(",{filter}=t=in:st=0:d={ds}"));
    }
    if ends.end {
        s.push_str(&format!(
            ",{filter}=t=out:st={}:d={ds}",
            secs_arg_ms(len.saturating_sub(d))
        ));
    }
    s
}

/// Fades on the joined result; `anull`/`null` when none.
fn final_fades(filter: &str, plan: &EditPlan, total: u64, d: u64) -> String {
    let ends = Ends {
        start: plan.transitions.fade_in,
        end: plan.transitions.fade_out,
    };
    let s = fades(filter, ends, total, d);
    match s.strip_prefix(',') {
        Some(rest) => rest.to_string(),
        None if filter == "afade" => "anull".into(),
        None => "null".into(),
    }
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
    fn arg_after(j: &FfmpegJob, key: &str) -> String {
        let a = args_str(j);
        let i = a.iter().position(|x| x == key).unwrap();
        a[i + 1].clone()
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

    #[test]
    fn whole_video_remux() {
        let jobs = build_jobs(
            &input(),
            &out_dir(),
            "My: Title",
            &plan(vec![], OutputMode::Separate, false, false, true, 1.0),
            &info(true),
        )
        .unwrap();
        assert_eq!(jobs.len(), 1);
        let j = &jobs[0];
        assert_eq!(j.output, out_dir().join("My Title.mp4"));
        assert_eq!(j.expected_duration, sec(60.0));
        let a = args_str(j);
        assert_eq!(arg_after(j, "-c"), "copy");
        assert!(!a.contains(&"-filter_complex".to_string()));
        assert!(a.windows(2).any(|w| w == ["-map", "0:a:0"]));
        let jobs = build_jobs(
            &input(),
            &out_dir(),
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
        let j = &build_jobs(&input(), &out_dir(), "t", &p, &info(true)).unwrap()[0];
        let a = args_str(j);
        for f in ["-nostdin", "-hide_banner", "-nostats", "-n"] {
            assert!(a.contains(&f.to_string()), "{f}");
        }
        assert!(!a.contains(&"-y".to_string()));
        assert_eq!(arg_after(j, "-progress"), "pipe:1");
        assert_eq!(arg_after(j, "-i"), input().to_string_lossy());
        assert_eq!(a.last().unwrap(), &j.output.to_string_lossy());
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
        )
        .unwrap()[0];
        assert!(Path::new(&arg_after(j, "-i")).is_absolute());
        assert!(j.output.is_absolute());
    }

    #[test]
    fn separate_with_fades() {
        let p = plan(
            vec![r(1.0, 4.0), r(10.5, 20.0)],
            OutputMode::Separate,
            true,
            true,
            true,
            0.5,
        );
        let jobs = build_jobs(&input(), &out_dir(), "Title", &p, &info(true)).unwrap();
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].output, out_dir().join("Title - clip 01.mp4"));
        assert_eq!(jobs[1].output, out_dir().join("Title - clip 02.mp4"));
        assert_eq!(jobs[1].expected_duration, sec(9.5));
        assert_eq!(arg_after(&jobs[1], "-ss"), "10.500");
        assert_eq!(arg_after(&jobs[1], "-t"), "9.500");
        assert_eq!(
            arg_after(&jobs[1], "-filter_complex"),
            "[0:v]trim=duration=9.500,setpts=PTS-STARTPTS,fade=t=in:st=0:d=0.500,fade=t=out:st=9.000:d=0.500[v];\
             [0:a]atrim=duration=9.500,asetpts=PTS-STARTPTS,afade=t=in:st=0:d=0.500,afade=t=out:st=9.000:d=0.500[a]"
        );
        let a = args_str(&jobs[0]);
        assert!(a.windows(2).any(|w| w == ["-map", "[v]"]));
        assert!(a.windows(2).any(|w| w == ["-map", "[a]"]));
    }

    #[test]
    fn separate_no_audio() {
        let p = plan(
            vec![r(1.0, 4.0)],
            OutputMode::Separate,
            false,
            true,
            false,
            0.5,
        );
        let j = &build_jobs(&input(), &out_dir(), "T", &p, &info(false)).unwrap()[0];
        assert_eq!(
            arg_after(j, "-filter_complex"),
            "[0:v]trim=duration=3.000,setpts=PTS-STARTPTS,fade=t=out:st=2.500:d=0.500[v]"
        );
        let a = args_str(j);
        assert!(!a.iter().any(|x| x == "[a]" || x == "-c:a"));
    }

    #[test]
    fn joined_dissolves() {
        let p = plan(
            vec![r(0.0, 3.0), r(5.0, 8.0), r(1.0, 4.0)],
            OutputMode::Joined,
            true,
            true,
            true,
            0.5,
        );
        let jobs = build_jobs(&input(), &out_dir(), "T", &p, &info(true)).unwrap();
        assert_eq!(jobs.len(), 1);
        let j = &jobs[0];
        assert_eq!(j.output, out_dir().join("T - edit.mp4"));
        assert_eq!(j.expected_duration, sec(8.0));
        assert_eq!(args_str(j).iter().filter(|x| *x == "-i").count(), 3);
        let fc = arg_after(j, "-filter_complex");
        let want = [
            "[0:v]trim=duration=3.000,setpts=PTS-STARTPTS,fps=30/1,tpad=stop=-1:stop_mode=clone,trim=duration=3.000,settb=AVTB,format=yuv420p[v0]",
            "[0:a]atrim=duration=3.000,asetpts=PTS-STARTPTS,apad,atrim=duration=3.000[a0]",
            "[1:v]trim=duration=3.000,setpts=PTS-STARTPTS,fps=30/1,tpad=stop=-1:stop_mode=clone,trim=duration=3.000,settb=AVTB,format=yuv420p[v1]",
            "[1:a]atrim=duration=3.000,asetpts=PTS-STARTPTS,apad,atrim=duration=3.000[a1]",
            "[2:v]trim=duration=3.000,setpts=PTS-STARTPTS,fps=30/1,tpad=stop=-1:stop_mode=clone,trim=duration=3.000,settb=AVTB,format=yuv420p[v2]",
            "[2:a]atrim=duration=3.000,asetpts=PTS-STARTPTS,apad,atrim=duration=3.000[a2]",
            "[v0][v1]xfade=transition=fade:duration=0.500:offset=2.500[vx1]",
            "[a0][a1]acrossfade=d=0.500:c1=tri:c2=tri[ax1]",
            "[vx1][v2]xfade=transition=fade:duration=0.500:offset=5.000[vx2]",
            "[ax1][a2]acrossfade=d=0.500:c1=tri:c2=tri[ax2]",
            "[vx2]fade=t=in:st=0:d=0.500,fade=t=out:st=7.500:d=0.500[v]",
            "[ax2]afade=t=in:st=0:d=0.500,afade=t=out:st=7.500:d=0.500[a]",
        ]
        .join(";");
        assert_eq!(fc, want);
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
        let j = &build_jobs(&input(), &out_dir(), "T", &p, &i).unwrap()[0];
        assert_eq!(j.expected_duration, sec(5.5));
        assert_eq!(
            arg_after(j, "-filter_complex"),
            "[0:v]trim=duration=3.000,setpts=PTS-STARTPTS,fps=30000/1001,tpad=stop=-1:stop_mode=clone,trim=duration=3.000,settb=AVTB,format=yuv420p[v0];\
             [1:v]trim=duration=2.500,setpts=PTS-STARTPTS,fps=30000/1001,tpad=stop=-1:stop_mode=clone,trim=duration=2.500,settb=AVTB,format=yuv420p[v1];\
             [v0][v1]concat=n=2:v=1:a=0[vc];[vc]null[v]"
        );
    }

    #[test]
    fn joined_concat_with_audio() {
        let p = plan(
            vec![r(0.0, 3.0), r(5.0, 7.5)],
            OutputMode::Joined,
            false,
            true,
            false,
            1.0,
        );
        let j = &build_jobs(&input(), &out_dir(), "T", &p, &info(true)).unwrap()[0];
        let fc = arg_after(j, "-filter_complex");
        assert!(
            fc.contains("[v0][a0][v1][a1]concat=n=2:v=1:a=1[vc][ac]"),
            "{fc}"
        );
        assert!(
            fc.ends_with("[vc]fade=t=out:st=4.500:d=1.000[v];[ac]afade=t=out:st=4.500:d=1.000[a]"),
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
        let j = &build_jobs(&input(), &out_dir(), "T", &p, &info(true)).unwrap()[0];
        assert_eq!(j.output, out_dir().join("T - edit.mp4"));
        assert!(!arg_after(j, "-filter_complex").contains("xfade"));
        assert_eq!(j.expected_duration, sec(3.0));
    }

    #[test]
    fn whole_video_with_fades_reencodes() {
        let p = plan(vec![], OutputMode::Joined, true, true, false, 1.0);
        let j = &build_jobs(&input(), &out_dir(), "T", &p, &info(true)).unwrap()[0];
        assert_eq!(j.output, out_dir().join("T.mp4"));
        assert!(arg_after(j, "-filter_complex").contains("fade=t=out:st=59.000:d=1.000"));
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
            build_jobs(&input(), &out_dir(), "T", &p, &info(true)),
            Err(CoreError::BadPlan(_))
        ));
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
        let j = &build_jobs(&input(), &out_dir(), "///", &p, &info(true)).unwrap()[0];
        assert_eq!(j.output, out_dir().join("video - clip 01.mp4"));
    }
}
