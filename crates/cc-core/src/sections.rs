//! Downloading only the parts of a long video that the clips need (DESIGN.md "Downloading
//! only the selected parts"): each range is padded, padded ranges that overlap or touch are
//! merged into one section, and every clip is later cut from the section file that holds it.
use std::time::Duration;

use crate::timecode::to_millis;
use crate::TimeRange;

/// Each range is widened by this much on both sides before it is downloaded.
pub const SECTION_PAD: Duration = Duration::from_secs(5);

/// When the sections would cover at least this share of the video (in per mille), the whole
/// video is downloaded instead: a section download is not faster then, and it is one more
/// thing that can go wrong.
pub const MAX_SHARE_PER_MILLE: u64 = 800;

/// A part of the video to download, on the video's own timeline (whole milliseconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Section {
    pub start: Duration,
    /// Where the section ends; with `to_end` it reaches the end of the video and is
    /// downloaded to the end of the stream (the length yt-dlp reports is often rounded).
    pub end: Duration,
    pub to_end: bool,
}

impl Section {
    /// Whether clip `r` (on the video's timeline) lies inside this section.
    pub fn holds(&self, r: &TimeRange) -> bool {
        r.start >= self.start && (self.to_end || r.end <= self.end)
    }

    pub fn len(&self) -> Duration {
        self.end.saturating_sub(self.start)
    }

    pub fn is_empty(&self) -> bool {
        self.len().is_zero()
    }
}

fn ms(v: u64) -> Duration {
    Duration::from_millis(v)
}

/// The sections to download for `ranges` (in any order, overlaps allowed) of a video of
/// `duration`: every range padded by `pad` on both sides, clamped to 0 and to `duration`, and
/// padded ranges that overlap or touch merged. Sorted by start, never overlapping. Empty when
/// there are no ranges.
pub fn plan_sections(ranges: &[TimeRange], duration: Duration, pad: Duration) -> Vec<Section> {
    let dur = to_millis(duration);
    let pad = to_millis(pad);
    let mut padded: Vec<(u64, u64)> = ranges
        .iter()
        .map(|r| {
            let s = to_millis(r.start).saturating_sub(pad).min(dur);
            let e = to_millis(r.end).saturating_add(pad).min(dur);
            (s, e.max(s))
        })
        .collect();
    padded.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (s, e) in padded {
        match out.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => out.push((s, e)),
        }
    }
    out.into_iter()
        .map(|(s, e)| Section {
            start: ms(s),
            end: ms(e),
            to_end: e >= dur,
        })
        .collect()
}

/// Index of the section that holds clip `r`.
pub fn section_of(r: &TimeRange, sections: &[Section]) -> Option<usize> {
    sections.iter().position(|s| s.holds(r))
}

/// Total length of the sections.
pub fn total_len(sections: &[Section]) -> Duration {
    sections.iter().map(Section::len).sum()
}

/// Whether downloading `sections` instead of the whole video of `duration` is worth it.
pub fn worth_it(sections: &[Section], duration: Duration) -> bool {
    let dur = u128::from(to_millis(duration));
    let total = u128::from(to_millis(total_len(sections)));
    !sections.is_empty() && dur > 0 && total * 1000 < dur * u128::from(MAX_SHARE_PER_MILLE)
}

/// The range `r` of the video translated onto the timeline of a section file whose time 0 is
/// `offset` in the video. `None` if `r` starts before the section.
pub fn translate(r: &TimeRange, offset: Duration) -> Option<TimeRange> {
    Some(TimeRange {
        start: r.start.checked_sub(offset)?,
        end: r.end.checked_sub(offset)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(a: f64, b: f64) -> TimeRange {
        TimeRange {
            start: Duration::from_secs_f64(a),
            end: Duration::from_secs_f64(b),
        }
    }

    fn sec(a: u64, b: u64, to_end: bool) -> Section {
        Section {
            start: ms(a),
            end: ms(b),
            to_end,
        }
    }

    const D: Duration = Duration::from_secs(7200);
    const P: Duration = SECTION_PAD;

    #[test]
    fn pads_both_sides() {
        assert_eq!(
            plan_sections(&[r(600.0, 720.0)], D, P),
            [sec(595_000, 725_000, false)]
        );
        assert!(plan_sections(&[], D, P).is_empty());
    }

    #[test]
    fn clamps_to_start_and_end() {
        assert_eq!(
            plan_sections(&[r(2.0, 10.0)], D, P),
            [sec(0, 15_000, false)]
        );
        // Reaching the end: downloaded to the end of the stream.
        assert_eq!(
            plan_sections(&[r(7190.0, 7198.0)], D, P),
            [sec(7_185_000, 7_200_000, true)]
        );
        assert_eq!(
            plan_sections(&[r(7100.0, 7200.0)], D, P),
            [sec(7_095_000, 7_200_000, true)]
        );
        // An end a little past the reported length (it is rounded) is clamped too.
        assert_eq!(
            plan_sections(&[r(7199.0, 7200.4)], D, P),
            [sec(7_194_000, 7_200_000, true)]
        );
    }

    #[test]
    fn merges_overlapping_and_touching() {
        // 100-110 and 118-130: padded 95-115 and 113-135 overlap.
        assert_eq!(
            plan_sections(&[r(118.0, 130.0), r(100.0, 110.0)], D, P),
            [sec(95_000, 135_000, false)]
        );
        // Padded 95-115 and 115-125 touch: one section.
        assert_eq!(
            plan_sections(&[r(100.0, 110.0), r(120.0, 120.5)], D, P),
            [sec(95_000, 125_500, false)]
        );
        // 1 ms apart: two sections.
        assert_eq!(
            plan_sections(&[r(100.0, 110.0), r(120.001, 121.0)], D, P),
            [sec(95_000, 115_000, false), sec(115_001, 126_000, false)]
        );
        // Same and nested ranges.
        assert_eq!(
            plan_sections(&[r(50.0, 60.0), r(50.0, 60.0), r(52.0, 53.0)], D, P),
            [sec(45_000, 65_000, false)]
        );
    }

    #[test]
    fn sorted_whatever_the_order_typed() {
        let s = plan_sections(&[r(5000.0, 5010.0), r(10.0, 20.0), r(3000.0, 3001.0)], D, P);
        assert_eq!(
            s,
            [
                sec(5_000, 25_000, false),
                sec(2_995_000, 3_006_000, false),
                sec(4_995_000, 5_015_000, false)
            ]
        );
        assert_eq!(total_len(&s), ms(20_000 + 11_000 + 20_000));
    }

    #[test]
    fn millisecond_ranges_stay_exact() {
        let s = plan_sections(&[r(61.237, 62.001)], D, P);
        assert_eq!(s, [sec(56_237, 67_001, false)]);
    }

    #[test]
    fn every_clip_has_its_section() {
        let ranges = [
            r(3000.0, 3001.0),
            r(10.0, 20.0),
            r(14.0, 30.0),
            r(7195.0, 7200.0),
        ];
        let s = plan_sections(&ranges, D, P);
        for x in &ranges {
            let i = section_of(x, &s).unwrap();
            assert!(s[i].start <= x.start && (s[i].to_end || x.end <= s[i].end));
        }
        // The last section is open-ended: a clip ending past the rounded length is held.
        assert_eq!(section_of(&r(7196.0, 7200.4), &s), Some(s.len() - 1));
        assert_eq!(section_of(&r(4000.0, 4001.0), &s), None);
    }

    #[test]
    fn worth_it_only_for_a_small_share() {
        let d = Duration::from_secs(100);
        assert!(worth_it(&[sec(0, 79_000, false)], d));
        assert!(!worth_it(&[sec(0, 80_000, false)], d));
        assert!(!worth_it(&[], d));
        assert!(!worth_it(&[sec(0, 1_000, false)], Duration::ZERO));
    }

    #[test]
    fn translates_onto_the_section_timeline() {
        let x = translate(&r(600.0, 720.5), ms(595_000)).unwrap();
        assert_eq!(x, r(5.0, 125.5));
        assert_eq!(translate(&r(1.0, 2.0), ms(1_500)), None);
        assert_eq!(translate(&r(1.5, 2.0), ms(1_500)).unwrap(), r(0.0, 0.5));
    }
}
