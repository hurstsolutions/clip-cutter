//! Output file names (DESIGN.md "Rules": output files).
use std::path::{Path, PathBuf};

/// Maximum stem length in characters (DESIGN.md).
const MAX_STEM_CHARS: usize = 80;
/// Also keep the stem well below the 255-byte name limit of APFS/NTFS, leaving room for
/// suffixes such as " - clip 01 (12).mp4".
const MAX_STEM_BYTES: usize = 200;

const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM0", "COM1", "COM2", "COM3", "COM4",
    "COM5", "COM6", "COM7", "COM8", "COM9", "COM¹", "COM²", "COM³", "LPT0", "LPT1", "LPT2", "LPT3",
    "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "LPT¹", "LPT²", "LPT³",
];

/// Characters that render as nothing and can disguise or blank a name: every Unicode
/// Default_Ignorable_Code_Point (bidi controls, zero-width characters, variation selectors,
/// tags, Hangul fillers, ...) plus the Braille blank and the other format controls.
fn is_invisible_format(c: char) -> bool {
    matches!(c,
        '\u{00AD}'                 // soft hyphen
        | '\u{034F}'               // combining grapheme joiner
        | '\u{061C}'               // Arabic letter mark
        | '\u{115F}'..='\u{1160}' // Hangul choseong/jungseong fillers
        | '\u{17B4}'..='\u{17B5}' // Khmer inherent vowels
        | '\u{180B}'..='\u{180F}' // Mongolian variation selectors, vowel separator
        | '\u{200B}'..='\u{200F}' // zero-width space/joiners, LRM, RLM
        | '\u{202A}'..='\u{202E}' // LRE, RLE, PDF, LRO, RLO
        | '\u{2060}'..='\u{206F}' // word joiner, invisible operators, LRI..PDI, deprecated
        | '\u{2800}'               // Braille pattern blank
        | '\u{3164}'               // Hangul filler
        | '\u{FE00}'..='\u{FE0F}' // variation selectors
        | '\u{FEFF}'               // BOM / zero-width no-break space
        | '\u{FFA0}'               // halfwidth Hangul filler
        | '\u{FFF0}'..='\u{FFFB}' // unassigned specials, interlinear annotation
        | '\u{1BCA0}'..='\u{1BCA3}' // shorthand format controls
        | '\u{1D173}'..='\u{1D17A}' // musical symbol format controls
        | '\u{E0000}'..='\u{E0FFF}' // tags, variation selectors supplement
    )
}

fn is_path_char(c: char) -> bool {
    matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
}

fn clean(title: &str) -> String {
    // Map: path characters and whitespace-like controls become a space; other controls and
    // invisible format characters are dropped. Then collapse runs of whitespace.
    let mut mapped = String::with_capacity(title.len());
    for c in title.chars() {
        if is_path_char(c) || c.is_whitespace() {
            mapped.push(' ');
        } else if c.is_control() || is_invisible_format(c) {
            continue;
        } else {
            mapped.push(c);
        }
    }
    let collapsed = mapped.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut s = trim_dots_spaces(&collapsed).to_string();

    // Cap length on a char boundary, then trim again (a cut may end in a space or dot).
    if s.chars().count() > MAX_STEM_CHARS || s.len() > MAX_STEM_BYTES {
        let mut cut = String::new();
        for c in s.chars().take(MAX_STEM_CHARS) {
            if cut.len() + c.len_utf8() > MAX_STEM_BYTES {
                break;
            }
            cut.push(c);
        }
        s = trim_dots_spaces(&cut).to_string();
    }

    // Windows reserved device names apply to the part before the first dot, ignoring case and
    // trailing spaces ("con.mp4", "Nul .x" are reserved).
    let base = s.split('.').next().unwrap_or("").trim_end();
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(base)) {
        s.insert(base.len(), '_');
    }
    s
}

fn trim_dots_spaces(s: &str) -> &str {
    s.trim_matches(|c: char| c == '.' || c.is_whitespace())
}

/// Make a title safe as a file name on macOS and Windows.
///
/// Strips control, bidi/invisible and path characters (path characters become spaces), collapses
/// whitespace, trims dots and spaces, caps at 80 characters (and 200 bytes), and avoids Windows
/// reserved names. Falls back to the sanitized `fallback` (normally the video id), then "video".
pub fn sanitize_file_stem(title: &str, fallback: &str) -> String {
    let s = clean(title);
    if !s.is_empty() {
        return s;
    }
    let f = clean(fallback);
    if !f.is_empty() {
        return f;
    }
    "video".to_string()
}

/// Return `dir/stem.ext`, or `dir/stem (2).ext` etc. if taken.
pub fn unique_output_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let ext = ext.trim_start_matches('.');
    let make = |n: u32| {
        let name = match (n, ext.is_empty()) {
            (1, true) => stem.to_string(),
            (1, false) => format!("{stem}.{ext}"),
            (_, true) => format!("{stem} ({n})"),
            (_, false) => format!("{stem} ({n}).{ext}"),
        };
        dir.join(name)
    };
    let mut n = 1;
    loop {
        let p = make(n);
        // symlink_metadata also sees dangling symlinks, which ffmpeg would follow.
        if std::fs::symlink_metadata(&p).is_err() || n == u32::MAX {
            return p;
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(t: &str) -> String {
        sanitize_file_stem(t, "dQw4w9WgXcQ")
    }

    #[test]
    fn plain_titles_unchanged() {
        assert_eq!(s("My Video"), "My Video");
        assert_eq!(s("Ünïcödé 日本語 🎬"), "Ünïcödé 日本語 🎬");
        assert_eq!(s("v1.2 release"), "v1.2 release");
    }

    #[test]
    fn path_chars() {
        assert_eq!(s("AC/DC: Live | Part 1"), "AC DC Live Part 1");
        assert_eq!(s(r#"a\b*c?d"e<f>g"#), "a b c d e f g");
        assert_eq!(s("../../etc/passwd"), "etc passwd");
        assert_eq!(s("C:\\Windows"), "C Windows");
    }

    #[test]
    fn controls_and_whitespace() {
        assert_eq!(s("a\u{0}b\u{7}c\u{1b}[31m"), "abc[31m");
        assert_eq!(s("line1\nline2\tx\r\n"), "line1 line2 x");
        assert_eq!(s("a\u{85}b"), "a b"); // NEL is whitespace
        assert_eq!(s("a\u{9f}b"), "ab"); // C1 control
    }

    #[test]
    fn bidi_and_invisible() {
        assert_eq!(s("evil\u{202E}4pm.exe"), "evil4pm.exe");
        assert_eq!(s("\u{2066}x\u{2069}\u{200F}y\u{200B}z\u{FEFF}"), "xyz");
        assert_eq!(s("\u{061C}a\u{200E}"), "a");
    }

    #[test]
    fn default_ignorables_and_fillers_dropped() {
        // QA security L4: each of these alone must fall back to the id.
        for c in [
            '\u{180E}',
            '\u{FE0F}',
            '\u{034F}',
            '\u{3164}',
            '\u{115F}',
            '\u{2800}',
            '\u{E0001}',
            '\u{00AD}',
            '\u{FFA0}',
            '\u{1160}',
            '\u{206F}',
            '\u{E0100}',
            '\u{1D173}',
        ] {
            let t: String = std::iter::repeat_n(c, 3).collect();
            assert_eq!(s(&t), "dQw4w9WgXcQ", "U+{:04X}", c as u32);
            assert_eq!(s(&format!("a{c}b")), "ab", "U+{:04X}", c as u32);
        }
        assert_eq!(s("\u{2764}\u{FE0F} love"), "\u{2764} love");
        assert_eq!(s("\u{3164} \u{2800} . \u{200B}"), "dQw4w9WgXcQ");
    }

    #[test]
    fn trims_dots_and_spaces() {
        assert_eq!(s("  ...hidden...  "), "hidden");
        assert_eq!(s(". . ."), "dQw4w9WgXcQ");
        assert_eq!(s("name. "), "name");
    }

    #[test]
    fn reserved_names() {
        assert_eq!(s("CON"), "CON_");
        assert_eq!(s("con"), "con_");
        assert_eq!(s("nul.txt"), "nul_.txt");
        assert_eq!(s("Com1"), "Com1_");
        assert_eq!(s("LPT9"), "LPT9_");
        assert_eq!(s("COM¹"), "COM¹_");
        assert_eq!(s("aux .x"), "aux_ .x");
        assert_eq!(s("CONSOLE"), "CONSOLE");
        assert_eq!(s("CON video"), "CON video");
        assert_eq!(s("COM10"), "COM10");
    }

    #[test]
    fn length_cap() {
        let long = "x".repeat(200);
        assert_eq!(s(&long).chars().count(), 80);
        let emoji = "🎬".repeat(100);
        let out = s(&emoji);
        assert!(
            out.len() <= 200 && out.chars().count() <= 80,
            "{}",
            out.len()
        );
        // Cut that ends in spaces/dots is re-trimmed.
        let t = format!("{}{}", "a".repeat(78), "  .b");
        assert_eq!(s(&t), "a".repeat(78));
    }

    #[test]
    fn fallback() {
        assert_eq!(s(""), "dQw4w9WgXcQ");
        assert_eq!(s("///"), "dQw4w9WgXcQ");
        assert_eq!(s("\u{202E}"), "dQw4w9WgXcQ");
        assert_eq!(sanitize_file_stem("", ""), "video");
        assert_eq!(sanitize_file_stem("", "../"), "video");
        assert_eq!(sanitize_file_stem("", "a/b"), "a b");
    }

    #[test]
    fn idempotent() {
        for t in [
            "AC/DC: x",
            "CON",
            "  .a. ",
            "evil\u{202E}x",
            &"y".repeat(90),
        ] {
            let once = s(t);
            assert_eq!(s(&once), once);
        }
    }

    #[test]
    fn unique_paths() {
        let dir = std::env::temp_dir().join(format!("cc-core-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p1 = unique_output_path(&dir, "clip", "mp4");
        assert_eq!(p1, dir.join("clip.mp4"));
        std::fs::write(&p1, b"x").unwrap();
        let p2 = unique_output_path(&dir, "clip", ".mp4");
        assert_eq!(p2, dir.join("clip (2).mp4"));
        std::fs::write(&p2, b"x").unwrap();
        assert_eq!(
            unique_output_path(&dir, "clip", "mp4"),
            dir.join("clip (3).mp4")
        );
        assert_eq!(
            unique_output_path(&dir, "other", "mp4"),
            dir.join("other.mp4")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
