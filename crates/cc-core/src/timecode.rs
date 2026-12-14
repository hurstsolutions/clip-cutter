//! Timecode parsing and formatting (DESIGN.md "Time ranges").
use std::time::Duration;

use crate::CoreError;

/// Largest accepted value of the first field, to keep arithmetic far from overflow.
const MAX_FIRST_FIELD_DIGITS: usize = 7;

/// Parse one timecode: `SS`, `SS.sss`, `M:SS`, `MM:SS.sss`, `H:MM:SS`, `H:MM:SS.sss`.
///
/// The first field may be any size (`90` is 90 s, `75:00` is 75 min). Later fields have one or
/// two digits and are below 60 (`1:2:3` is 1:02:03). At most three decimals (millisecond
/// precision); the whole part may be left out (`.5`) and a trailing point is allowed (`10.`).
pub fn parse_timecode(s: &str) -> Result<Duration, CoreError> {
    let t = s.trim();
    let bad = |why: &str| CoreError::BadTimecode(format!("\"{t}\" is not a valid time: {why}"));
    if t.is_empty() {
        return Err(CoreError::BadTimecode("missing time".into()));
    }
    let (main, frac) = match t.split_once('.') {
        Some((m, f)) => (m, Some(f)),
        None => (t, None),
    };
    let millis = match frac {
        None => 0,
        Some(f) => {
            if !f.bytes().all(|b| b.is_ascii_digit()) {
                return Err(bad("expected digits after the decimal point"));
            }
            if f.len() > 3 {
                return Err(bad("use at most 3 decimals (milliseconds)"));
            }
            if f.is_empty() && main.is_empty() {
                return Err(bad("expected a number like 75, 1:15 or 1:02:03.5"));
            }
            // Pad to three digits: ".5" is 500 ms.
            let padded = format!("{f:0<3}");
            padded.parse::<u64>().map_err(|_| bad("bad decimals"))?
        }
    };
    // ".5": no whole part means zero seconds.
    let main = if main.is_empty() { "0" } else { main };
    let fields: Vec<&str> = main.split(':').collect();
    if fields.len() > 3 {
        return Err(bad("use at most H:MM:SS"));
    }
    let mut total: u64 = 0;
    for (i, field) in fields.iter().enumerate() {
        if field.is_empty() || !field.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad("expected a number like 75, 1:15 or 1:02:03.5"));
        }
        let unit_name = match fields.len() - i {
            1 => "seconds",
            2 => "minutes",
            _ => "hours",
        };
        let v: u64 = if i == 0 {
            if field.len() > MAX_FIRST_FIELD_DIGITS {
                return Err(bad("value is too large"));
            }
            field.parse().map_err(|_| bad("value is too large"))?
        } else {
            if field.len() > 2 {
                return Err(bad(&format!("{unit_name} must have one or two digits")));
            }
            let v: u64 = field.parse().map_err(|_| bad("bad number"))?;
            if v >= 60 {
                return Err(bad(&format!("{unit_name} must be below 60")));
            }
            v
        };
        total = total * 60 + v;
    }
    Ok(Duration::from_millis(total * 1000 + millis))
}

/// Round a duration to whole milliseconds.
pub(crate) fn to_millis(d: Duration) -> u64 {
    // Round to nearest ms; durations here are far below u64::MAX ms.
    ((d.as_nanos() + 500_000) / 1_000_000) as u64
}

/// Seconds with exactly three decimals, for ffmpeg arguments ("12.345").
pub(crate) fn secs_arg_ms(ms: u64) -> String {
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

/// Human-readable timecode for messages: `M:SS`, `H:MM:SS`, with `.sss` when not whole.
pub fn format_timecode(d: Duration) -> String {
    let ms = to_millis(d);
    let (h, m, s, f) = (
        ms / 3_600_000,
        (ms / 60_000) % 60,
        (ms / 1000) % 60,
        ms % 1000,
    );
    let mut out = if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    };
    if f != 0 {
        out.push_str(&format!(".{f:03}"));
    }
    out
}

/// Seconds for messages: "0.5 s", "1.25 s".
pub(crate) fn format_secs(d: Duration) -> String {
    let ms = to_millis(d);
    let mut s = format!("{}.{:03}", ms / 1000, ms % 1000);
    while s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    format!("{s} s")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn accepts_all_forms() {
        assert_eq!(parse_timecode("0").unwrap(), ms(0));
        assert_eq!(parse_timecode("7").unwrap(), ms(7000));
        assert_eq!(parse_timecode("90").unwrap(), ms(90_000));
        assert_eq!(parse_timecode("12.5").unwrap(), ms(12_500));
        assert_eq!(parse_timecode("12.05").unwrap(), ms(12_050));
        assert_eq!(parse_timecode("12.345").unwrap(), ms(12_345));
        assert_eq!(parse_timecode("1:05").unwrap(), ms(65_000));
        assert_eq!(parse_timecode("01:05.250").unwrap(), ms(65_250));
        assert_eq!(parse_timecode("75:00").unwrap(), ms(4_500_000));
        assert_eq!(parse_timecode("1:02:03").unwrap(), ms(3_723_000));
        assert_eq!(parse_timecode("1:02:03.4").unwrap(), ms(3_723_400));
        assert_eq!(parse_timecode("10:00:00").unwrap(), ms(36_000_000));
        assert_eq!(parse_timecode("  3:00  ").unwrap(), ms(180_000));
        assert_eq!(parse_timecode("0:59.999").unwrap(), ms(59_999));
        // QA #11: single-digit fields, ".5", trailing point.
        assert_eq!(parse_timecode("1:2:3").unwrap(), ms(3_723_000));
        assert_eq!(parse_timecode("1:5").unwrap(), ms(65_000));
        assert_eq!(parse_timecode("0:5.25").unwrap(), ms(5_250));
        assert_eq!(parse_timecode(".5").unwrap(), ms(500));
        assert_eq!(parse_timecode("5.").unwrap(), ms(5_000));
        assert_eq!(parse_timecode("0:10.").unwrap(), ms(10_000));
        assert_eq!(parse_timecode("1:02:03.").unwrap(), ms(3_723_000));
    }

    #[test]
    fn rejects_bad_input() {
        for s in [
            "", " ", "abc", "1:60", "1:005", "60:60", "1:2:3:4", "1:00:60", "1:60:00", "1.2345",
            ".", "..5", "5..", "1.2.3", "-5", "+5", "1:", ":30", "1::30", "1.5:30", "1 30", "1e3",
            "٣", "12345678", "end", ":.5", "1:.5", ". 5",
        ] {
            assert!(parse_timecode(s).is_err(), "accepted {s:?}");
        }
    }

    #[test]
    fn error_messages_are_specific() {
        let e = parse_timecode("1:75").unwrap_err().to_string();
        assert!(e.contains("seconds must be below 60"), "{e}");
        let e = parse_timecode("1:75:00").unwrap_err().to_string();
        assert!(e.contains("minutes must be below 60"), "{e}");
        let e = parse_timecode("1.2345").unwrap_err().to_string();
        assert!(e.contains("3 decimals"), "{e}");
        assert!(matches!(
            parse_timecode("x"),
            Err(CoreError::BadTimecode(_))
        ));
    }

    #[test]
    fn formats() {
        assert_eq!(format_timecode(ms(0)), "0:00");
        assert_eq!(format_timecode(ms(10_000)), "0:10");
        assert_eq!(format_timecode(ms(65_250)), "1:05.250");
        assert_eq!(format_timecode(ms(3_723_000)), "1:02:03");
        assert_eq!(secs_arg_ms(0), "0.000");
        assert_eq!(secs_arg_ms(12_345), "12.345");
        assert_eq!(format_secs(ms(500)), "0.5 s");
        assert_eq!(format_secs(ms(3000)), "3 s");
        assert_eq!(format_secs(ms(1250)), "1.25 s");
    }

    #[test]
    fn round_trip() {
        for v in [
            0u64, 1, 999, 1000, 59_999, 60_000, 3_599_999, 3_600_000, 86_400_123,
        ] {
            assert_eq!(parse_timecode(&format_timecode(ms(v))).unwrap(), ms(v));
        }
    }

    #[test]
    fn to_millis_rounds() {
        assert_eq!(to_millis(Duration::from_micros(1499)), 1);
        assert_eq!(to_millis(Duration::from_micros(1500)), 2);
    }
}
