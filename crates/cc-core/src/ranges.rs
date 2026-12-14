//! Parsing the ranges text box (DESIGN.md "Time ranges").
use std::time::Duration;

use crate::timecode::{format_timecode, parse_timecode};
use crate::{CoreError, TimeRange, END_TOLERANCE, MAX_RANGES, MIN_RANGE};

/// Range separators besides "to": hyphen-minus, en and em dash, minus sign, hyphen,
/// non-breaking hyphen, figure dash, small/fullwidth hyphen-minus and small em dash.
fn is_dash(c: char) -> bool {
    matches!(
        c,
        '-' | '–'
            | '—'
            | '\u{2212}'
            | '\u{2010}'
            | '\u{2011}'
            | '\u{2012}'
            | '\u{FE58}'
            | '\u{FE63}'
            | '\u{FF0D}'
    )
}

/// Parse the ranges text box. `duration` resolves `end` and is used for bounds checks when given.
pub fn parse_ranges(text: &str, duration: Option<Duration>) -> Result<Vec<TimeRange>, CoreError> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        for item in line.split([',', ';']) {
            let item = item.trim();
            if item.is_empty() {
                continue;
            }
            let range = parse_one(item, duration)
                .map_err(|why| CoreError::BadRange(format!("Line {line_no}: {why}")))?;
            out.push(range);
            if out.len() > MAX_RANGES {
                return Err(CoreError::BadRange(format!(
                    "Line {line_no}: too many ranges (at most {MAX_RANGES})"
                )));
            }
        }
    }
    Ok(out)
}

/// Split `start - end` on the single separator. Returns trimmed (start, end).
fn split_range(item: &str) -> Result<(&str, &str), String> {
    let dashes: Vec<(usize, char)> = item.char_indices().filter(|(_, c)| is_dash(*c)).collect();
    let lower = item.to_ascii_lowercase();
    let to_pos: Vec<usize> = lower.match_indices("to").map(|(i, _)| i).collect();
    let expected = || format!("expected \"start - end\" (for example 1:20 - 1:45), got \"{item}\"");
    match (dashes.as_slice(), to_pos.as_slice()) {
        ([(i, c)], []) => Ok((item[..*i].trim(), item[*i + c.len_utf8()..].trim())),
        ([], [i]) => Ok((item[..*i].trim(), item[*i + 2..].trim())),
        ([], []) => Err(expected()),
        _ => Err(format!(
            "\"{item}\" has more than one separator; write one range as \"start - end\""
        )),
    }
}

fn parse_one(item: &str, duration: Option<Duration>) -> Result<TimeRange, String> {
    let (start_s, end_s) = split_range(item)?;
    if start_s.is_empty() {
        return Err(format!("missing start time in \"{item}\""));
    }
    if end_s.is_empty() {
        return Err(format!("missing end time in \"{item}\""));
    }
    let start = parse_timecode(start_s).map_err(|e| e.to_string())?;
    let end = if end_s.eq_ignore_ascii_case("end") {
        duration
            .ok_or_else(|| "\"end\" needs the video length, which is not known yet".to_string())?
    } else {
        parse_timecode(end_s).map_err(|e| e.to_string())?
    };
    if let Some(total) = duration {
        if start >= total {
            return Err(format!(
                "start {start_s} is not before the end of the video ({})",
                format_timecode(total)
            ));
        }
        if end > total + END_TOLERANCE {
            return Err(format!(
                "end {end_s} is after the end of the video ({})",
                format_timecode(total)
            ));
        }
    }
    // YouTube rounds the duration it shows: an end up to 0.5 s past the real end means the end.
    let end = duration.map_or(end, |total| end.min(total));
    if end < start {
        return Err(format!("end {end_s} is before start {start_s}"));
    }
    if end - start < MIN_RANGE {
        return Err(format!("range {start_s} - {end_s} is shorter than 0.1 s"));
    }
    Ok(TimeRange { start, end })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: f64) -> Duration {
        Duration::from_millis((v * 1000.0).round() as u64)
    }
    fn r(a: f64, b: f64) -> TimeRange {
        TimeRange {
            start: s(a),
            end: s(b),
        }
    }
    fn err(text: &str, d: Option<Duration>) -> String {
        parse_ranges(text, d).unwrap_err().to_string()
    }

    #[test]
    fn empty_and_blank() {
        assert_eq!(parse_ranges("", None).unwrap(), vec![]);
        assert_eq!(parse_ranges("\n  \n\t\n", Some(s(10.0))).unwrap(), vec![]);
        assert_eq!(parse_ranges(" , ;; ", None).unwrap(), vec![]);
    }

    #[test]
    fn separators() {
        let want = vec![r(10.0, 20.0)];
        for t in [
            "10-20",
            "10 - 20",
            "0:10–0:20",
            "0:10 — 0:20",
            "10 to 20",
            "10to20",
            "10 TO 20",
            "  10 -20  ",
            "10\u{2013}20",
            "10\u{2212}20",
            "0:10 \u{2212} 0:20",
            "10\u{2014}20",
            "10 \u{2010} 20",
            "10\u{FF0D}20",
        ] {
            assert_eq!(parse_ranges(t, None).unwrap(), want, "{t}");
        }
    }

    #[test]
    fn multiple_lines_commas_semicolons_keep_order() {
        let got = parse_ranges(
            "1:00-1:10\n\n0:05 - 0:07, 0:06-0:09; 2:00.5 - end\r\n",
            Some(s(180.0)),
        )
        .unwrap();
        assert_eq!(
            got,
            vec![r(60.0, 70.0), r(5.0, 7.0), r(6.0, 9.0), r(120.5, 180.0)]
        );
    }

    #[test]
    fn end_keyword() {
        assert_eq!(
            parse_ranges("1:00 - END", Some(s(90.0))).unwrap(),
            vec![r(60.0, 90.0)]
        );
        assert!(err("1:00 - end", None).contains("Line 1: \"end\" needs the video length"));
    }

    #[test]
    fn end_before_start_names_line() {
        assert_eq!(
            err("0:01-0:02\n0:20 - 0:10", None),
            "Line 2: end 0:10 is before start 0:20"
        );
    }

    #[test]
    fn line_numbers_count_blank_lines() {
        assert!(err("\n\n5-1", None).starts_with("Line 3: "));
    }

    #[test]
    fn too_short_and_empty() {
        assert!(err("5 - 5", None).contains("shorter than 0.1 s"));
        assert!(err("5 - 5.099", None).contains("shorter than 0.1 s"));
        assert_eq!(parse_ranges("5 - 5.1", None).unwrap(), vec![r(5.0, 5.1)]);
    }

    #[test]
    fn bounds_against_duration() {
        let d = Some(s(60.0));
        assert_eq!(parse_ranges("0:50 - 1:00", d).unwrap(), vec![r(50.0, 60.0)]);
        // Up to 0.5 s past the end is clamped (YouTube's rounded duration).
        assert_eq!(
            parse_ranges("0:50 - 1:00.001\n0:59 - 1:00.5", d).unwrap(),
            vec![r(50.0, 60.0), r(59.0, 60.0)]
        );
        assert_eq!(
            err("0:50 - 1:00.501", d),
            "Line 1: end 1:00.501 is after the end of the video (1:00)"
        );
        assert!(err("1:00.2 - 1:00.4", d).contains("start 1:00.2 is not before"));
        assert!(err("1:00 - end", d).contains("start 1:00 is not before the end"));
        assert!(err("2:00 - 1:00", d).contains("start 2:00"));
        // Without a duration no bounds check.
        assert!(parse_ranges("0:50 - 9:00", None).is_ok());
    }

    #[test]
    fn malformed() {
        assert!(err("10", None).contains("expected \"start - end\""));
        assert!(err("- 10", None).contains("missing start"));
        assert!(err("10 -", None).contains("missing end"));
        assert!(err("1-2-3", None).contains("more than one separator"));
        assert!(err("1 to 2 - 3", None).contains("more than one separator"));
        assert!(err("-1 - 2", None).contains("more than one separator"));
        let e = err("0:00 - 0:61", None);
        assert!(
            e.starts_with("Line 1: ") && e.contains("seconds must be below 60"),
            "{e}"
        );
        assert!(matches!(
            parse_ranges("x-y", None),
            Err(CoreError::BadRange(_))
        ));
    }

    #[test]
    fn max_ranges() {
        let ok: String = (0..50).map(|i| format!("{i} - {}.5\n", i)).collect();
        assert_eq!(parse_ranges(&ok, None).unwrap().len(), 50);
        let too_many = format!("{ok}50 - 51");
        assert!(err(&too_many, None).contains("too many ranges (at most 50)"));
        let one_line: String = (0..51).map(|i| format!("{i}-{i}.5,")).collect();
        assert!(err(&one_line, None).starts_with("Line 1: too many"));
    }

    #[test]
    fn relaxed_timecodes_qa11() {
        assert_eq!(
            parse_ranges("1:2:3 \u{2212} 1:2:4.5\n.5 - 0:10.", None).unwrap(),
            vec![r(3723.0, 3724.5), r(0.5, 10.0)]
        );
    }

    #[test]
    fn overlaps_allowed() {
        assert_eq!(
            parse_ranges("0-10\n5-15", None).unwrap(),
            vec![r(0.0, 10.0), r(5.0, 15.0)]
        );
    }
}
