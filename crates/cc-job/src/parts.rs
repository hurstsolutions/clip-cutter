//! Downloading only the parts of the video the clips need (DESIGN.md "Downloading only the
//! selected parts"): which parts, reading them, and moving every clip onto its part's
//! timeline. The download itself is [`Pipeline::download_sections`].
use std::path::{Path, PathBuf};
use std::time::Duration;

use cc_core::activity::ActivityLine;
use cc_core::sections::{plan_sections, section_of, total_len, worth_it, Section, SECTION_PAD};
use cc_core::{ClipSource, FfmpegJob, MediaInfo};
use cc_download::VideoInfo;

use crate::disk::DISK_FULL_PREFIX;
use crate::job::{clock, describe_media, make_plan, CheckedRequest, JobError, Pipeline};

/// What the cutting needs from the download, however it was made.
pub(crate) struct Prepared {
    pub jobs: Vec<FfmpegJob>,
    /// Bytes and length of what was downloaded, for the disk-space estimate.
    pub src_bytes: u64,
    pub src_duration: Duration,
}

/// How far before its section a part may start (the keyframe it is cut from).
const MAX_PRE_ROLL: Duration = Duration::from_secs(60);
/// How far after its section's start a part may start (audio packets are ~20 ms).
const PART_START_LATE: Duration = Duration::from_millis(100);

/// Why the parts could not be used.
#[derive(Debug)]
pub(crate) enum PartsError {
    /// The part download or its files did not work: the whole video may.
    Fallback(JobError),
    /// An error the whole video would give too (a range or plan error): report it.
    Fatal(JobError),
}

/// The sections to download for this job, or `None` for the whole video (the reason is
/// logged when the user asked for parts).
pub(crate) fn sections_for(
    p: &dyn Pipeline,
    req: &CheckedRequest,
    info: &VideoInfo,
    activity: &mut dyn FnMut(ActivityLine),
) -> Option<Vec<Section>> {
    if !req.sections_only || req.ranges_text.trim().is_empty() {
        return None;
    }
    let mut whole = |why: &str| {
        activity(ActivityLine::app(format!(
            "Downloading the whole video: {why}"
        )))
    };
    let Some(duration) = info.duration else {
        whole("its length is unknown, so the parts to download cannot be picked.");
        return None;
    };
    let ranges = match p.parse_ranges(&req.ranges_text, duration) {
        Ok(r) if !r.is_empty() => r,
        Ok(_) => return None,
        Err(_) => {
            whole("the time ranges do not fit the video's length.");
            return None;
        }
    };
    let sections = plan_sections(&ranges, duration, SECTION_PAD);
    let total = total_len(&sections);
    if !worth_it(&sections, duration) {
        whole(&format!(
            "the selected parts ({}) are most of it.",
            clock(total)
        ));
        return None;
    }
    let n = sections.len();
    activity(ActivityLine::app(format!(
        "Downloading only the selected {}: {} of {} (each range plus {} s before and after)",
        if n == 1 {
            "part".to_string()
        } else {
            format!("parts ({n})")
        },
        clock(total),
        clock(duration),
        SECTION_PAD.as_secs()
    )));
    Some(sections)
}

/// Whether a failed part download is worth trying again as the whole video. Not when it was
/// cancelled, the video cannot be had at all, YouTube asked for a bot check, or a drive is
/// full: the whole video would fail the same way.
pub(crate) fn may_fall_back(e: &JobError) -> bool {
    let m = match e {
        JobError::Cancelled => return false,
        JobError::Tool { message, .. } | JobError::Failed(message) => message,
    };
    !(m.starts_with("video unavailable:")
        || m.contains(cc_download::BOT_CHECK)
        || m.starts_with(DISK_FULL_PREFIX)
        || crate::job::mentions_disk_full(m))
}

fn fallback(m: String) -> PartsError {
    PartsError::Fallback(JobError::Failed(m))
}

/// Read the downloaded `files` (one per section), check that they hold every clip, and plan
/// the jobs that cut each clip from its file.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare(
    p: &dyn Pipeline,
    req: &CheckedRequest,
    info: &VideoInfo,
    sections: &[Section],
    files: &[PathBuf],
    stem: &str,
    work: &Path,
    activity: &mut dyn FnMut(ActivityLine),
) -> Result<Prepared, PartsError> {
    let n = sections.len();
    if n == 0 || files.len() != n {
        return Err(fallback(format!("{} files for {n} parts", files.len())));
    }
    let mut medias: Vec<MediaInfo> = Vec::with_capacity(n);
    for (i, (s, f)) in sections.iter().zip(files).enumerate() {
        let m = p.probe(f, activity).map_err(PartsError::Fallback)?;
        activity(ActivityLine::app(format!(
            "Downloaded part {} of {n} (from {}): {}",
            i + 1,
            clock(s.start),
            describe_media(&m)
        )));
        medias.push(m);
    }
    let first = medias[0].clone();
    let same = |m: &MediaInfo| {
        (m.width, m.height, m.fps, m.has_audio, m.sar, m.full_range)
            == (
                first.width,
                first.height,
                first.fps,
                first.has_audio,
                first.sar,
                first.full_range,
            )
    };
    if !medias.iter().all(same) {
        return Err(fallback(
            "the downloaded parts are not all in the same format".into(),
        ));
    }
    // Each part keeps the video's timestamps (yt-dlp runs ffmpeg with `-copyts`): it starts
    // at the keyframe before its section, at most a few seconds early. A part that starts at
    // zero far into the video was written without them; where it sits is then a guess.
    for (i, (s, m)) in sections.iter().zip(&medias).enumerate() {
        if m.start > s.start + PART_START_LATE || m.start + MAX_PRE_ROLL < s.start {
            return Err(fallback(format!(
                "part {} of {n} starts at {}, not just before {}",
                i + 1,
                clock(m.start),
                clock(s.start)
            )));
        }
    }
    // Where each file ends on the video's timeline.
    let ends: Vec<Duration> = medias.iter().map(|m| m.start + m.duration).collect();
    let last = n - 1;
    // A last part that runs to the end shows the video's real length (yt-dlp's is rounded):
    // `end` in the ranges means that, as it does for the whole video.
    let video_len = if sections[last].to_end {
        ends[last]
    } else {
        info.duration
            .unwrap_or(ends[last])
            .max(ends.iter().copied().max().unwrap_or_default())
    };
    let ranges = p
        .parse_ranges(&req.ranges_text, video_len)
        .map_err(PartsError::Fatal)?;
    let mut sources = Vec::with_capacity(ranges.len());
    for (k, r) in ranges.iter().enumerate() {
        let Some(j) = section_of(r, sections) else {
            return Err(fallback(format!(
                "clip {} ({} - {}) is in none of the downloaded parts",
                k + 1,
                clock(r.start),
                clock(r.end)
            )));
        };
        // A clip that ends past its file's end would be cut short (padded with a still frame):
        // only the end of the video may be a little before the end typed (it is clamped).
        let room = if j == last && sections[j].to_end {
            cc_core::END_TOLERANCE
        } else {
            Duration::ZERO
        };
        if r.end > ends[j] + room {
            return Err(fallback(format!(
                "part {} of {n} ends at {}, before clip {} ends ({})",
                j + 1,
                clock(ends[j]),
                k + 1,
                clock(r.end)
            )));
        }
        sources.push(ClipSource {
            input: files[j].clone(),
            offset: medias[j].start,
        });
    }
    // The parts as one video: their format, and as long as the last one reaches.
    let media = MediaInfo {
        duration: video_len.min(ends.iter().copied().max().unwrap_or(video_len)),
        ..first
    };
    let plan = make_plan(req, ranges);
    p.validate_plan(&plan, &media).map_err(PartsError::Fatal)?;
    let jobs = p
        .build_jobs_from_sources(&sources, &req.output_dir, stem, &plan, &media, work)
        .map_err(PartsError::Fatal)?;
    let src_bytes = files
        .iter()
        .map(|f| std::fs::metadata(f).map(|m| m.len()).unwrap_or(0))
        .sum();
    let src_duration = medias.iter().map(|m| m.duration).sum();
    Ok(Prepared {
        jobs,
        src_bytes,
        src_duration,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job::{check_request, run_job, JobEnv, JobRequest, ProgressEvent, Stage};
    use cc_core::{EditPlan, OutputMode, TimeRange};
    use cc_download::{DlProgress, VideoUrl};
    use std::cell::RefCell;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    const HOUR2: Duration = Duration::from_secs(7200);

    /// A pipeline with a 2-hour video, real range parsing, plan checks and job building, and
    /// downloads that write small files.
    #[derive(Default)]
    struct Fake {
        /// yt-dlp's length; `None`: unknown.
        length: Option<Duration>,
        /// The error the part download fails with.
        sections_error: Option<JobError>,
        /// Length of each part file from its section's start, by part index (default: the
        /// section's length). Each file starts 1.5 s before its section (a keyframe).
        part_lengths: Vec<Duration>,
        /// Probed start of a part file instead, by part index.
        part_starts: Vec<Option<Duration>>,
        /// The real length of the whole video (probe of the whole download).
        real_length: Option<Duration>,
        sections: RefCell<Vec<Vec<Section>>>,
        part_files: RefCell<Vec<PathBuf>>,
        whole_downloads: RefCell<usize>,
        sources: RefCell<Vec<ClipSource>>,
        plan: RefCell<Option<EditPlan>>,
    }

    impl Pipeline for Fake {
        fn validate_url(&self, _: &str) -> Result<VideoUrl, JobError> {
            Ok(VideoUrl {
                id: "dQw4w9WgXcQ".into(),
            })
        }
        fn fetch_info(
            &self,
            url: &VideoUrl,
            _: &Arc<AtomicBool>,
            _: &mut dyn FnMut(ActivityLine),
        ) -> Result<VideoInfo, JobError> {
            Ok(VideoInfo {
                id: url.id.clone(),
                title: "Long".into(),
                duration: self.length,
                thumbnail: None,
            })
        }
        fn download(
            &self,
            url: &VideoUrl,
            work: &Path,
            _: &Arc<AtomicBool>,
            on: &mut dyn FnMut(DlProgress),
            _: &mut dyn FnMut(ActivityLine),
        ) -> Result<PathBuf, JobError> {
            *self.whole_downloads.borrow_mut() += 1;
            on(DlProgress {
                fraction: 1.0,
                ..Default::default()
            });
            let f = work.join(format!("{}.mp4", url.id));
            std::fs::write(&f, b"whole").unwrap();
            Ok(f)
        }
        fn download_sections(
            &self,
            url: &VideoUrl,
            sections: &[Section],
            work: &Path,
            _: &Arc<AtomicBool>,
            on: &mut dyn FnMut(DlProgress),
            _: &mut dyn FnMut(ActivityLine),
        ) -> Result<Vec<PathBuf>, JobError> {
            self.sections.borrow_mut().push(sections.to_vec());
            if let Some(e) = &self.sections_error {
                return Err(e.clone());
            }
            let mut files = Vec::new();
            for (i, s) in sections.iter().enumerate() {
                on(DlProgress {
                    fraction: (i + 1) as f32 / sections.len() as f32,
                    part: i + 1,
                    parts: sections.len(),
                    ..Default::default()
                });
                let f = work.join(format!("{}.{}.mp4", url.id, s.start.as_millis()));
                std::fs::write(&f, b"part").unwrap();
                files.push(f);
            }
            *self.part_files.borrow_mut() = files.clone();
            Ok(files)
        }
        fn probe(
            &self,
            input: &Path,
            _: &mut dyn FnMut(ActivityLine),
        ) -> Result<MediaInfo, JobError> {
            let media = |duration, start| MediaInfo {
                duration,
                has_audio: true,
                width: 1280,
                height: 720,
                fps: (30, 1),
                sar: (1, 1),
                full_range: false,
                start,
            };
            let parts = self.part_files.borrow();
            let Some(i) = parts.iter().position(|p| p == input) else {
                return Ok(media(self.real_length.unwrap_or(HOUR2), Duration::ZERO));
            };
            let s = self.sections.borrow().last().unwrap()[i];
            // Like a real part: from the keyframe 1.5 s before (or 0).
            let start = self
                .part_starts
                .get(i)
                .copied()
                .flatten()
                .unwrap_or_else(|| s.start.saturating_sub(Duration::from_millis(1500)));
            let len = self.part_lengths.get(i).copied().unwrap_or(s.end - s.start);
            Ok(media(len + s.start.saturating_sub(start), start))
        }
        fn parse_ranges(&self, text: &str, d: Duration) -> Result<Vec<TimeRange>, JobError> {
            Ok(cc_core::parse_ranges(text, Some(d))?)
        }
        fn validate_plan(&self, plan: &EditPlan, info: &MediaInfo) -> Result<(), JobError> {
            *self.plan.borrow_mut() = Some(plan.clone());
            Ok(cc_core::validate_plan(plan, info)?)
        }
        fn file_stem(&self, title: &str, _: &str) -> String {
            title.into()
        }
        fn build_jobs(
            &self,
            input: &Path,
            out: &Path,
            stem: &str,
            plan: &EditPlan,
            info: &MediaInfo,
            work: &Path,
        ) -> Result<Vec<FfmpegJob>, JobError> {
            Ok(cc_core::build_jobs(input, out, stem, plan, info, work)?)
        }
        fn build_jobs_from_sources(
            &self,
            sources: &[ClipSource],
            out: &Path,
            stem: &str,
            plan: &EditPlan,
            info: &MediaInfo,
            work: &Path,
        ) -> Result<Vec<FfmpegJob>, JobError> {
            *self.sources.borrow_mut() = sources.to_vec();
            Ok(cc_core::build_jobs_from_sources(
                sources, out, stem, plan, info, work,
            )?)
        }
        fn check_plan_early(&self, req: &CheckedRequest, length: Duration) -> Result<(), JobError> {
            crate::job::early_plan_check(req, length)
        }
        fn run(
            &self,
            job: &FfmpegJob,
            _: &Arc<AtomicBool>,
            _: &mut dyn FnMut(f32, &str),
            _: &mut dyn FnMut(ActivityLine),
        ) -> Result<PathBuf, JobError> {
            Ok(job.output.clone())
        }
    }

    struct Outcome {
        last: ProgressEvent,
        events: Vec<ProgressEvent>,
        log: Vec<String>,
        _temp: tempfile::TempDir,
    }

    fn run(f: &Fake, ranges: &str, mode: OutputMode, sections_only: bool) -> Outcome {
        let temp = tempfile::tempdir().unwrap();
        let req = JobRequest {
            url: "https://youtu.be/dQw4w9WgXcQ".into(),
            ranges_text: ranges.into(),
            mode,
            fade_in: false,
            fade_out: false,
            between: true,
            dissolve_secs: 1.0,
            output_dir: temp.path().join("out").to_string_lossy().into_owned(),
            sections_only,
        };
        let checked = check_request(&req).unwrap();
        let mut events = vec![];
        let mut log = vec![];
        let mut emit = |e: ProgressEvent| events.push(e);
        let mut activity = |l: ActivityLine| log.push(l.text);
        let mut env = JobEnv {
            id: 1,
            cancel: Arc::new(AtomicBool::new(false)),
            temp_parent: temp.path().to_path_buf(),
            emit: &mut emit,
            on_output: &mut |_| {},
            activity: &mut activity,
        };
        let last = run_job(f, &checked, &mut env);
        // The work folder is gone, with every part file.
        let left: Vec<_> = std::fs::read_dir(temp.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .filter(|n| n != "out")
            .collect();
        assert!(left.is_empty(), "{left:?}");
        Outcome {
            last,
            events,
            log,
            _temp: temp,
        }
    }

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    fn long() -> Fake {
        Fake {
            length: Some(HOUR2),
            ..Default::default()
        }
    }

    /// The 1 s default dissolve needs clips longer than 1 s (2 s with a dissolve or fade on
    /// both ends): that is said before anything is downloaded, parts or whole video.
    #[test]
    fn a_clip_too_short_for_the_dissolve_fails_before_the_download() {
        for sections_only in [true, false] {
            let f = long();
            let o = run(
                &f,
                "0:10 - 0:10.8\n0:30 - 0:40",
                OutputMode::Joined,
                sections_only,
            );
            assert_eq!(o.last.stage, Stage::Error, "{:?}", o.last);
            assert!(
                o.last.message.contains("Clip 1") && o.last.message.contains("dissolve"),
                "{}",
                o.last.message
            );
            assert_eq!(*f.whole_downloads.borrow(), 0);
            assert!(f.sections.borrow().is_empty());
            assert!(!o.events.iter().any(|e| e.stage == Stage::Download));
        }
        // Lenient: a clip to `end` is checked against the longest the video can be (yt-dlp
        // rounds), and range errors are left to the checks after the download.
        let f = long();
        let o = run(
            &f,
            "1:59:59.2 - end\n0:30 - 0:40",
            OutputMode::Joined,
            false,
        );
        assert_eq!(*f.whole_downloads.borrow(), 1, "{:?}", o.last);
        let f = long();
        let o = run(&f, "2:00:01 - 2:00:05", OutputMode::Joined, false);
        assert_eq!(*f.whole_downloads.borrow(), 1, "{:?}", o.last);
    }

    #[test]
    fn two_minutes_of_a_two_hour_video() {
        let f = long();
        let o = run(
            &f,
            "1:00:00 - 1:02:00\n0:10 - 0:20",
            OutputMode::Joined,
            true,
        );
        assert_eq!(o.last.stage, Stage::Done, "{:?} {:#?}", o.last, o.log);
        assert_eq!(*f.whole_downloads.borrow(), 0);
        let s = f.sections.borrow()[0].clone();
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].start, s[0].end), (secs(5), secs(25)));
        assert_eq!((s[1].start, s[1].end), (secs(3595), secs(3725)));
        // Clip 1 is cut from the second file, clip 2 from the first, each at its offset.
        let src = f.sources.borrow().clone();
        let files = f.part_files.borrow().clone();
        // Each file's offset is where it really starts (its first frame), not the section.
        let ms = Duration::from_millis;
        assert_eq!(
            src[0],
            ClipSource {
                input: files[1].clone(),
                offset: ms(3_593_500)
            }
        );
        assert_eq!(
            src[1],
            ClipSource {
                input: files[0].clone(),
                offset: ms(3_500)
            }
        );
        // The plan keeps the video's own times.
        let plan = f.plan.borrow().clone().unwrap();
        assert_eq!(plan.ranges[0].start, secs(3600));
        assert!(
            o.log
                .iter()
                .any(|l| l.contains("Downloading only the selected parts (2): 2:30 of 2:00:00")),
            "{:#?}",
            o.log
        );
        assert!(o
            .events
            .iter()
            .any(|e| e.message.starts_with("Downloading part 2 of 2")));
        assert!(o
            .events
            .iter()
            .any(|e| e.message == "Reading the downloaded parts"));
        let mut prev = 0.0;
        for e in &o.events {
            assert!(e.percent >= prev, "{e:?}");
            prev = e.percent;
        }
    }

    #[test]
    fn a_part_without_the_video_timestamps_falls_back() {
        // As if ffmpeg had not kept the timestamps: the part says it starts at 0.
        let f = Fake {
            part_starts: vec![Some(Duration::ZERO)],
            ..long()
        };
        let o = run(&f, "1:00:00 - 1:02:00", OutputMode::Separate, true);
        assert_eq!(o.last.stage, Stage::Done, "{:?} {:#?}", o.last, o.log);
        assert_eq!(*f.whole_downloads.borrow(), 1);
        assert!(
            o.log
                .iter()
                .any(|l| l.contains("part 1 of 1 starts at 0:00, not just before 59:55")),
            "{:#?}",
            o.log
        );
        // A part from the very start of the video does start at 0.
        let f = long();
        let o = run(&f, "0:02 - 0:10", OutputMode::Separate, true);
        assert_eq!(o.last.stage, Stage::Done);
        assert_eq!(*f.whole_downloads.borrow(), 0);
        assert_eq!(f.sources.borrow()[0].offset, Duration::ZERO);
    }

    #[test]
    fn off_unknown_length_or_most_of_the_video_downloads_it_whole() {
        let f = long();
        assert_eq!(
            run(&f, "10-20", OutputMode::Separate, false).last.stage,
            Stage::Done
        );
        assert!(f.sections.borrow().is_empty());
        let f = Fake::default();
        let o = run(&f, "10-20", OutputMode::Separate, true);
        assert_eq!(o.last.stage, Stage::Done);
        assert!(f.sections.borrow().is_empty());
        assert!(
            o.log.iter().any(|l| l.contains("its length is unknown")),
            "{:#?}",
            o.log
        );
        let f = long();
        let o = run(&f, "0 - 1:40:00", OutputMode::Separate, true);
        assert_eq!(o.last.stage, Stage::Done);
        assert!(f.sections.borrow().is_empty());
        assert!(
            o.log.iter().any(|l| l.contains("are most of it")),
            "{:#?}",
            o.log
        );
        // No ranges: the whole video, nothing said.
        let f = long();
        let o = run(&f, " \n", OutputMode::Separate, true);
        assert_eq!(o.last.stage, Stage::Done, "{:?}", o.last);
        assert!(f.sections.borrow().is_empty());
        assert!(!o.log.iter().any(|l| l.contains("whole video:")));
    }

    #[test]
    fn a_failed_part_download_falls_back_to_the_whole_video_once() {
        let f = Fake {
            sections_error: Some(JobError::Tool {
                message: "yt-dlp failed: ffmpeg exited with code 8".into(),
                output: "ERROR: ffmpeg exited with code 8".into(),
            }),
            ..long()
        };
        let o = run(&f, "1:00:00 - 1:02:00", OutputMode::Separate, true);
        assert_eq!(o.last.stage, Stage::Done, "{:?}", o.last);
        assert_eq!(f.sections.borrow().len(), 1);
        assert_eq!(*f.whole_downloads.borrow(), 1);
        assert!(o.log.iter().any(|l| l.contains(
            "Downloading only the selected parts did not work (yt-dlp failed: ffmpeg exited with code 8). Downloading the whole video instead."
        )), "{:#?}", o.log);
        assert!(o
            .events
            .iter()
            .any(|e| e.message == "Downloading the whole video instead"));
    }

    #[test]
    fn no_fall_back_when_the_whole_video_would_fail_too() {
        for e in [
            JobError::Cancelled,
            JobError::Failed("video unavailable: this video is private.".into()),
            JobError::Failed(format!("yt-dlp failed: {}", cc_download::BOT_CHECK)),
            JobError::Failed("io: No space left on device (os error 28)".into()),
        ] {
            let f = Fake {
                sections_error: Some(e.clone()),
                ..long()
            };
            let o = run(&f, "1:00:00 - 1:02:00", OutputMode::Separate, true);
            let want = if e == JobError::Cancelled {
                Stage::Cancelled
            } else {
                Stage::Error
            };
            assert_eq!(o.last.stage, want, "{e:?}");
            assert_eq!(*f.whole_downloads.borrow(), 0, "{e:?}");
        }
    }

    #[test]
    fn a_part_shorter_than_its_clips_falls_back() {
        let f = Fake {
            // Part 1 should be 130 s; it came back with 100 s.
            part_lengths: vec![secs(100)],
            ..long()
        };
        let o = run(&f, "1:00:00 - 1:02:00", OutputMode::Separate, true);
        assert_eq!(o.last.stage, Stage::Done, "{:?}", o.last);
        assert_eq!(*f.whole_downloads.borrow(), 1);
        assert!(
            o.log
                .iter()
                .any(|l| l.contains("part 1 of 1 ends at 1:01:35, before clip 1 ends (1:02:00)")),
            "{:#?}",
            o.log
        );
        // The whole video was cut, not the parts.
        assert!(f.part_files.borrow().iter().all(|p| !p.exists()));
    }

    #[test]
    fn end_means_the_real_end_of_the_last_part() {
        // yt-dlp says 2:00:00; the stream really ends at 1:59:59.5.
        let f = Fake {
            part_lengths: vec![Duration::from_millis(64_500)],
            ..long()
        };
        let o = run(&f, "1:59:00 - end", OutputMode::Separate, true);
        assert_eq!(o.last.stage, Stage::Done, "{:?}", o.last);
        let s = f.sections.borrow()[0].clone();
        assert!(s[0].to_end && s[0].start == secs(7135));
        let plan = f.plan.borrow().clone().unwrap();
        assert_eq!(plan.ranges[0].end, Duration::from_millis(7_199_500));
        // A range error is reported as it would be for the whole video (no second download).
        let f = Fake {
            part_lengths: vec![Duration::from_millis(60_000)],
            ..long()
        };
        let o = run(&f, "1:59:00 - 2:00:00", OutputMode::Separate, true);
        assert_eq!(o.last.stage, Stage::Error);
        assert!(
            o.last.message.contains("after the end of the video"),
            "{:?}",
            o.last
        );
        assert_eq!(*f.whole_downloads.borrow(), 0);
    }

    #[test]
    fn fall_back_rules() {
        assert!(may_fall_back(&JobError::Failed(
            "yt-dlp failed: part 1 of 2 was not found".into()
        )));
        assert!(may_fall_back(&JobError::Tool {
            message: "yt-dlp failed: HTTP Error 403: Forbidden".into(),
            output: String::new()
        }));
        assert!(!may_fall_back(&JobError::Cancelled));
        assert!(!may_fall_back(&JobError::Failed(format!(
            "{DISK_FULL_PREFIX} for the temporary files"
        ))));
    }
}
