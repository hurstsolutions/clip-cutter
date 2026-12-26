use super::*;

const ID: &str = "dQw4w9WgXcQ";

fn ok(s: &str) -> String {
    match validate_url(s) {
        Ok(v) => v.id,
        Err(e) => panic!("{s:?} rejected: {e}"),
    }
}

fn rejected(s: &str) {
    match validate_url(s) {
        Err(DlError::BadUrl(_)) => {}
        other => panic!("{s:?} should be rejected, got {other:?}"),
    }
}

#[test]
fn accepts_good_urls() {
    let good = [
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        "https://youtube.com/watch?v=dQw4w9WgXcQ",
        "https://m.youtube.com/watch?v=dQw4w9WgXcQ",
        "https://music.youtube.com/watch?v=dQw4w9WgXcQ&si=abc",
        "http://www.youtube.com/watch?v=dQw4w9WgXcQ",
        "HTTPS://WWW.YOUTUBE.COM/watch?v=dQw4w9WgXcQ",
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42s",
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PLxyz&index=3",
        "https://www.youtube.com/watch?feature=share&v=dQw4w9WgXcQ",
        "https://www.youtube.com/watch/?v=dQw4w9WgXcQ",
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ#t=10",
        "https://youtu.be/dQw4w9WgXcQ",
        "https://youtu.be/dQw4w9WgXcQ?si=xyz&t=5",
        "https://youtu.be/dQw4w9WgXcQ/",
        "https://www.youtube.com/shorts/dQw4w9WgXcQ",
        "https://youtube.com/shorts/dQw4w9WgXcQ?feature=share",
        "https://www.youtube.com/live/dQw4w9WgXcQ",
        "https://www.youtube.com/embed/dQw4w9WgXcQ",
        "  https://youtu.be/dQw4w9WgXcQ \n",
        "\thttps://www.youtube.com/watch?v=dQw4w9WgXcQ\r\n",
    ];
    for g in good {
        assert_eq!(ok(g), ID, "{g}");
    }
    assert_eq!(ok("https://youtu.be/a-b_C123456"), "a-b_C123456");
}

#[test]
fn rejects_bad_urls() {
    let long = format!(
        "https://www.youtube.com/watch?v={ID}&x={}",
        "a".repeat(2100)
    );
    let bad = [
        "",
        "   ",
        "dQw4w9WgXcQ",
        "www.youtube.com/watch?v=dQw4w9WgXcQ",
        "youtube.com/watch?v=dQw4w9WgXcQ",
        "ftp://www.youtube.com/watch?v=dQw4w9WgXcQ",
        "javascript://www.youtube.com/watch?v=dQw4w9WgXcQ",
        "file:///etc/passwd",
        "https://user@youtube.com/watch?v=dQw4w9WgXcQ",
        "https://user:pw@www.youtube.com/watch?v=dQw4w9WgXcQ",
        "https://www.youtube.com@evil.com/watch?v=dQw4w9WgXcQ",
        "https://evil.com@www.youtube.com/watch?v=dQw4w9WgXcQ",
        "https://www.youtube.com:443/watch?v=dQw4w9WgXcQ",
        "https://www.youtube.com:8080/watch?v=dQw4w9WgXcQ",
        "https://youtube.com.evil.com/watch?v=dQw4w9WgXcQ",
        "https://evilyoutube.com/watch?v=dQw4w9WgXcQ",
        "https://www.youtube.co/watch?v=dQw4w9WgXcQ",
        "https://youtube.com./watch?v=dQw4w9WgXcQ",
        "https://gaming.youtube.com/watch?v=dQw4w9WgXcQ",
        "https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ",
        "https://xn--youtube-xyz.com/watch?v=dQw4w9WgXcQ",
        "https://www.yоutube.com/watch?v=dQw4w9WgXcQ", // Cyrillic o
        "https://youtu.be/dQw4w9WgXcQ\u{202e}",
        "https://www.youtube.com/playlist?list=PL1234567890",
        "https://www.youtube.com/watch?list=PL1234567890",
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ&v=aaaaaaaaaaa",
        "https://www.youtube.com/watch?v=dQw4w9WgXc",
        "https://www.youtube.com/watch?v=dQw4w9WgXcQQ",
        "https://www.youtube.com/watch?v=dQw4w9WgX%51",
        "https://www.youtube.com/watch?v=dQw4w9WgXc!",
        "https://www.youtube.com/watch",
        "https://www.youtube.com/",
        "https://www.youtube.com",
        "https://www.youtube.com/channel/UCabcdefghijk",
        "https://www.youtube.com/@someone",
        "https://www.youtube.com/v/dQw4w9WgXcQ",
        "https://www.youtube.com/shorts/dQw4w9WgXcQ/extra",
        "https://www.youtube.com/shorts/",
        "https://youtu.be/",
        "https://youtu.be/dQw4w9WgXcQ/extra",
        "https://youtu.be/watch?v=dQw4w9WgXcQ",
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ extra",
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ\nhttps://evil.com",
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ\u{0}",
        "https://www.youtube.com\\@evil.com/watch?v=dQw4w9WgXcQ",
        "https:\\\\www.youtube.com/watch?v=dQw4w9WgXcQ",
        "https:/www.youtube.com/watch?v=dQw4w9WgXcQ",
        "--exec=rm https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        "-https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        &long,
    ];
    for b in bad {
        rejected(b);
    }
}

#[test]
fn canonical_url_drops_everything_else() {
    let v = validate_url("https://music.youtube.com/watch?v=dQw4w9WgXcQ&list=PL1&t=4").unwrap();
    assert_eq!(v.canonical(), "https://www.youtube.com/watch?v=dQw4w9WgXcQ");
}

fn strs(a: &[OsString]) -> Vec<String> {
    a.iter().map(|s| s.to_str().unwrap().to_string()).collect()
}

fn url() -> VideoUrl {
    VideoUrl { id: ID.into() }
}

fn assert_safe(args: &[String]) {
    assert!(
        args.iter()
            .all(|a| a != "--exec" && !a.starts_with("--exec=")),
        "{args:?}"
    );
    assert!(
        args.iter()
            .all(|a| !a.contains("cookies") || a.starts_with("--no-cookies")),
        "{args:?}"
    );
    assert!(args.contains(&"--ignore-config".to_string()));
    for f in [
        "--no-playlist",
        "--restrict-filenames",
        "--no-cache-dir",
        "--no-exec",
        "--no-plugin-dirs",
    ] {
        assert!(args.iter().any(|a| a == f), "missing {f}");
    }
    let dd = args.iter().position(|a| a == "--").expect("-- present");
    assert_eq!(
        &args[dd + 1..],
        [url().canonical()],
        "URL is the only thing after --"
    );
    assert_eq!(args.iter().filter(|a| a.contains("youtube.com")).count(), 1);
}

#[test]
fn info_args_are_safe() {
    let a = strs(&info_args(&url(), None, None));
    assert_safe(&a);
    assert!(!a.iter().any(|x| x.contains("js-runtimes")));
    assert!(!a.iter().any(|x| x == "--ffmpeg-location"));
    assert!(a.contains(&"--dump-single-json".into()));
    assert!(a.contains(&"--skip-download".into()));
    // The look-up sees the same ffmpeg as the download (no "ffmpeg not found" warning).
    let a = strs(&info_args(&url(), Some(Path::new("/opt/ff/ffmpeg")), None));
    assert_safe(&a);
    let at = a.iter().position(|x| x == "--ffmpeg-location").unwrap();
    assert_eq!(a[at + 1], "/opt/ff/ffmpeg");
    assert!(at < a.iter().position(|x| x == "--").unwrap());
}

#[test]
fn download_args_are_safe() {
    let a = strs(&download_args(
        Path::new("/opt/ff/ffmpeg"),
        Some(Path::new("/opt/deno/deno")),
        Input::Url(&url()),
        Path::new("/tmp/w%(id)s"),
        &[],
    ));
    assert_safe(&a);
    let js = a.iter().position(|x| x == "--js-runtimes").unwrap();
    assert_eq!(a[js - 1], "--no-js-runtimes");
    // `std::path::absolute` adds the current drive on Windows (`D:\\opt\\deno\\deno`).
    let deno_abs = std::path::absolute("/opt/deno/deno").unwrap();
    assert_eq!(a[js + 1], format!("deno:{}", deno_abs.display()));
    let after = |flag: &str| a[a.iter().position(|x| x == flag).unwrap() + 1].clone();
    assert_eq!(after("--ffmpeg-location"), "/opt/ff/ffmpeg");
    assert_eq!(after("--paths"), "/tmp/w%(id)s");
    assert_eq!(after("--output"), "%(id)s.%(ext)s");
    assert_eq!(after("--merge-output-format"), "mp4");
    assert_eq!(after("-f"), FORMAT);
    assert!(after("--progress-template").starts_with("download:CCPROG "));
    assert!(a.contains(&"--newline".into()));
}

#[test]
fn download_args_from_info_json_keep_every_flag() {
    let json = std::path::absolute("/tmp/w/.info.json").unwrap();
    let u = url();
    let from_url = strs(&download_args(
        Path::new("/opt/ff/ffmpeg"),
        Some(Path::new("/opt/deno/deno")),
        Input::Url(&u),
        Path::new("/tmp/w"),
        &[],
    ));
    let a = strs(&download_args(
        Path::new("/opt/ff/ffmpeg"),
        Some(Path::new("/opt/deno/deno")),
        Input::InfoJson(&json),
        Path::new("/tmp/w"),
        &[],
    ));
    // Everything the URL download passes, except `-- <URL>`, in the same order.
    let dd = from_url.iter().position(|x| x == "--").unwrap();
    assert_eq!(a[..dd], from_url[..dd]);
    // The file goes right after the flag, as its value, and nothing follows it.
    assert_eq!(
        a[dd..],
        ["--load-info-json".to_string(), json.display().to_string()]
    );
    assert!(json.is_absolute() && !a.last().unwrap().starts_with('-'));
    assert!(!a.iter().any(|x| x == "--"));
    assert!(!a.iter().any(|x| x.contains("youtube.com")));
    assert!(!a.iter().any(|x| x == "--exec"));
    for f in [
        "--ignore-config",
        "--no-plugin-dirs",
        "--no-playlist",
        "--no-exec",
        "--no-cookies",
        "--no-cookies-from-browser",
        "--restrict-filenames",
        "--no-cache-dir",
        "--no-js-runtimes",
    ] {
        assert!(a.iter().any(|x| x == f), "missing {f}");
    }
    let after = |flag: &str| a[a.iter().position(|x| x == flag).unwrap() + 1].clone();
    // -f still selects the formats from the loaded JSON's format list.
    assert_eq!(after("-f"), FORMAT);
    assert_eq!(after("--ffmpeg-location"), "/opt/ff/ffmpeg");
    assert_eq!(after("--paths"), "/tmp/w");
    assert_eq!(after("--output"), "%(id)s.%(ext)s");
}

#[test]
fn stale_info_failures() {
    assert!(stale_info_failure(
        "ERROR: unable to download video data: HTTP Error 403: Forbidden"
    ));
    assert!(stale_info_failure(
        "ERROR: [download] Got error: HTTP Error 410: Gone"
    ));
    assert!(!stale_info_failure(
        "ERROR: [youtube] x: Video unavailable. This video has been removed"
    ));
    assert!(!stale_info_failure("ERROR: No space left on device"));
}

#[test]
fn progress_lines() {
    let p = parse_progress("CCPROG downloading 500 1000 NA NA NA 137").unwrap();
    assert_eq!(
        p,
        ProgressLine {
            finished: false,
            fraction: Some(0.5),
            format_id: "137".into(),
            downloaded: Some(500),
            total: Some(1000),
            speed: None,
            eta: None,
        }
    );
    let p = parse_progress("CCPROG downloading 500 NA 2000.7 NA NA 137 3145728.5 25").unwrap();
    assert_eq!(
        (p.downloaded, p.total, p.speed, p.eta),
        (Some(500), Some(2000), Some(3145728.5), Some(25.0))
    );
    let p = parse_progress("CCPROG downloading 250 NA 1000.5 NA NA 140").unwrap();
    assert!((p.fraction.unwrap() - 250.0 / 1000.5).abs() < 1e-9);
    let p = parse_progress("CCPROG downloading NA NA NA 3 12 hls-1080").unwrap();
    assert_eq!(p.fraction, Some(0.25));
    let p = parse_progress("CCPROG finished 1000 1000 NA NA NA 137").unwrap();
    assert!(p.finished);
    assert_eq!(p.fraction, Some(1.0));
    assert_eq!(
        parse_progress("CCPROG downloading NA NA NA NA NA 137")
            .unwrap()
            .fraction,
        None
    );
    assert_eq!(
        parse_progress("CCPROG downloading 2000 1000 NA NA NA 137")
            .unwrap()
            .fraction,
        Some(1.0)
    );
    assert_eq!(
        parse_progress("CCPROG downloading 5 0 NA NA NA 137")
            .unwrap()
            .fraction,
        None
    );
    assert_eq!(parse_progress("[download] 50% of 10MiB"), None);
    assert_eq!(parse_progress("CCPROG"), None);
    assert_eq!(parse_progress("CCPROG downloading 1"), None);
    assert_eq!(parse_format_count("CCFMT 137+140"), Some(2));
    assert_eq!(parse_format_count("CCFMT 18"), Some(1));
    assert_eq!(parse_format_count("CCFMT NA"), None);
    assert_eq!(parse_format_count("CCFILE x"), None);
}

#[test]
fn tracker_combines_video_then_audio() {
    let mut t = ProgressTracker::default();
    t.set_streams(2);
    let line = |s: &str| parse_progress(s).unwrap();
    let a = t
        .update(&line("CCPROG downloading 50 100 NA NA NA 137"))
        .unwrap();
    assert!((a - 0.45).abs() < 1e-6);
    assert!(
        t.update(&line("CCPROG downloading 40 100 NA NA NA 137"))
            .is_none(),
        "never goes back"
    );
    let b = t
        .update(&line("CCPROG finished 100 100 NA NA NA 137"))
        .unwrap();
    assert!((b - 0.9).abs() < 1e-6);
    let c = t
        .update(&line("CCPROG downloading 50 100 NA NA NA 140"))
        .unwrap();
    assert!((c - 0.95).abs() < 1e-6);
    let d = t
        .update(&line("CCPROG finished 100 100 NA NA NA 140"))
        .unwrap();
    assert!(
        (d - 0.99).abs() < 1e-6,
        "capped below 1 until the file exists"
    );
}

#[test]
fn tracker_single_stream() {
    let mut t = ProgressTracker::default();
    let f = t
        .update(&parse_progress("CCPROG downloading 30 100 NA NA NA 18").unwrap())
        .unwrap();
    assert!((f - 0.3).abs() < 1e-6);
}

#[test]
fn error_mapping() {
    let un = |s: &str| matches!(map_error(s), DlError::Unavailable(_));
    assert!(un("ERROR: [youtube] dQw4w9WgXcQ: Private video. Sign in if you've been granted access to this video"));
    assert!(un("ERROR: [youtube] dQw4w9WgXcQ: Video unavailable"));
    assert!(un("ERROR: [youtube] dQw4w9WgXcQ: Video unavailable. This video has been removed by the uploader"));
    assert!(un("ERROR: [youtube] dQw4w9WgXcQ: Sign in to confirm your age. This video may be inappropriate for some users."));
    assert!(un(
        "ERROR: [youtube] dQw4w9WgXcQ: This live event will begin in 3 hours."
    ));
    assert!(un("ERROR: [youtube] dQw4w9WgXcQ: Premieres in 2 days"));
    assert!(un(
        "ERROR: [youtube] x: Join this channel to get access to members-only content"
    ));
    assert!(un(
        "ERROR: [youtube] x: The uploader has not made this video available in your country"
    ));
    match map_error("ERROR: [youtube] x: Private video") {
        DlError::Unavailable(m) => assert!(m.contains("private")),
        e => panic!("{e:?}"),
    }
    match map_error("ERROR: [youtube] x: Sign in to confirm your age") {
        DlError::Unavailable(m) => assert!(m.contains("age")),
        e => panic!("{e:?}"),
    }
    match map_error("ERROR: [youtube] x: Sign in to confirm you’re not a bot. Use --cookies") {
        DlError::Ytdlp(m) => assert_eq!(
            m,
            "YouTube asked to confirm you're not a bot. This usually passes after a few \
             minutes; wait and try again. If an \"Update yt-dlp\" button shows at the \
             bottom, updating can also help."
        ),
        e => panic!("{e:?}"),
    }
    match map_error(
        "WARNING: something\nERROR: [youtube] dQw4w9WgXcQ: Something odd happened\nmore",
    ) {
        DlError::Ytdlp(m) => assert_eq!(m, "Something odd happened"),
        e => panic!("{e:?}"),
    }
    match map_error("ERROR: unable to download video data: HTTP Error 403: Forbidden") {
        DlError::Ytdlp(m) => assert_eq!(
            m,
            "unable to download video data: HTTP Error 403: Forbidden. If an \"Update yt-dlp\" \
             button shows at the bottom, updating often fixes this."
        ),
        e => panic!("{e:?}"),
    }
    assert_eq!(
        map_error(""),
        DlError::Ytdlp("yt-dlp exited with an error".into())
    );
}

#[test]
fn info_parsing() {
    let j = r#"{"id":"dQw4w9WgXcQ","title":" Never Gonna ","duration":212.5,"thumbnail":"https://i.ytimg.com/vi/x.jpg","_type":"video","live_status":"not_live"}"#;
    let i = parse_info(j, &url()).unwrap();
    assert_eq!(i.title, "Never Gonna");
    assert_eq!(i.duration, Some(Duration::from_secs_f64(212.5)));
    assert_eq!(i.thumbnail.as_deref(), Some("https://i.ytimg.com/vi/x.jpg"));
    let i = parse_info(
        r#"{"id":"dQw4w9WgXcQ","duration":null,"thumbnail":"javascript:x"}"#,
        &url(),
    )
    .unwrap();
    assert_eq!(i.title, ID);
    assert_eq!(i.duration, None);
    assert_eq!(i.thumbnail, None);
    assert!(matches!(
        parse_info(r#"{"id":"dQw4w9WgXcQ","is_live":true}"#, &url()),
        Err(DlError::Unavailable(_))
    ));
    assert!(matches!(
        parse_info(r#"{"id":"dQw4w9WgXcQ","_type":"playlist"}"#, &url()),
        Err(DlError::Unavailable(_))
    ));
    assert!(matches!(
        parse_info(r#"{"id":"aaaaaaaaaaa"}"#, &url()),
        Err(DlError::Ytdlp(_))
    ));
    assert!(matches!(
        parse_info("not json", &url()),
        Err(DlError::Ytdlp(_))
    ));
}

#[test]
fn info_duration_is_bounded() {
    let parse = |d: &str| {
        parse_info(&format!(r#"{{"id":"dQw4w9WgXcQ","duration":{d}}}"#), &url())
            .unwrap()
            .duration
    };
    // Used to panic in Duration::from_secs_f64.
    assert_eq!(parse("1e20"), None);
    assert_eq!(parse("1e308"), None);
    assert_eq!(parse("1e9"), None);
    assert_eq!(parse("-1"), None);
    // yt-dlp reports 0 when it does not know the length: unknown, not 0:00.
    assert_eq!(parse("0"), None);
    assert_eq!(parse("0.0"), None);
    assert_eq!(parse("-0.0"), None);
    assert_eq!(parse("0.5"), Some(Duration::from_millis(500)));
    assert_eq!(parse("86400.5"), Some(Duration::from_secs_f64(86400.5)));
    assert_eq!(duration_from_json(f64::NAN), None);
    assert_eq!(duration_from_json(f64::INFINITY), None);
}

#[test]
fn format_selector_never_picks_av1() {
    let alts: Vec<&str> = FORMAT.split('/').collect();
    assert_eq!(alts.len(), 5, "{FORMAT}");
    // H.264 + AAC first, then VP9.
    assert!(alts[0].starts_with("bv*[vcodec^=avc1][height<=1080]+ba[ext=m4a]"));
    assert!(alts[1].starts_with("bv*[vcodec^=vp]"));
    for alt in &alts {
        // The video part of every alternative must pin a non-AV1 codec or exclude AV1.
        let video = alt.split('+').next().unwrap();
        assert!(
            video.contains("[vcodec^=avc1]")
                || video.contains("[vcodec^=vp]")
                || video.contains("[vcodec!^=av01]"),
            "{alt} may select AV1"
        );
        assert!(!video.contains("?"), "{alt}: unknown codecs must not pass");
    }
    assert!(!FORMAT.contains(char::is_whitespace));
}

#[test]
fn versions() {
    assert!(looks_like_version("2026.12.12"));
    assert!(looks_like_version("2026.12.12.232415"));
    assert!(!looks_like_version("2026.12"));
    assert!(!looks_like_version("v2026.12.12"));
    assert!(version_key("2026.12.12") > version_key("2026.02.28"));
    assert!(version_key("2026.12.12.1") > version_key("2026.12.12"));
}

#[test]
fn js_runtime_path_is_absolute() {
    let a = strs(&js_runtime_args(Some(Path::new("bin/deno"))));
    let spec = a[2].strip_prefix("deno:").unwrap();
    assert!(Path::new(spec).is_absolute(), "{spec}");
    assert!(spec.ends_with("deno"));
    assert!(js_runtime_args(None).is_empty());
}

#[cfg(unix)]
#[test]
fn runner_times_out_and_idles_out() {
    use std::time::Instant;
    let cancel = Arc::new(AtomicBool::new(false));
    for (timeout, idle) in [
        (Some(Duration::from_millis(300)), None),
        (None, Some(Duration::from_millis(300))),
    ] {
        let mut cmd = process::command(Path::new("sleep"));
        cmd.arg("5");
        let start = Instant::now();
        let r = process::run(
            cmd,
            Limits {
                timeout,
                idle_timeout: idle,
                max_stdout: 1024,
                step: "testing",
            },
            &cancel,
            &mut |_, _| {},
        );
        assert!(matches!(r, Err(DlError::Timeout(_))), "{r:?}");
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}

/// A timeout says which step and after how long, and keeps the tool's last 40 stderr lines.
#[cfg(unix)]
#[test]
fn timeout_keeps_the_stderr_tail() {
    let cancel = Arc::new(AtomicBool::new(false));
    let mut cmd = process::command(Path::new("/bin/sh"));
    cmd.args([
        "-c",
        "i=0; while [ $i -lt 50 ]; do echo \"line $i\" >&2; i=$((i+1)); done; sleep 5",
    ]);
    let mut seen = 0;
    let r = process::run(
        cmd,
        Limits {
            timeout: Some(Duration::from_millis(1000)),
            idle_timeout: None,
            max_stdout: 1024,
            step: "getting the video info",
        },
        &cancel,
        &mut |_, _| seen += 1,
    );
    let e = r.unwrap_err();
    assert_eq!(
        e.to_string(),
        "sh timed out while getting the video info: no answer after 1 s."
    );
    assert!(matches!(e.base(), DlError::Timeout(_)));
    let out = e.output().expect("stderr kept");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 40);
    assert_eq!((lines[0], lines[39]), ("line 10", "line 49"));
    assert_eq!(seen, 50);
}

#[test]
fn progress_descriptions() {
    let p = DlProgress {
        fraction: 0.4,
        stream: 1,
        streams: 2,
        downloaded_bytes: Some(45_000_000),
        total_bytes: Some(120_000_000),
        speed_bps: Some(3_100_000.0),
        eta_secs: Some(25.0),
        merging: false,
        part: 0,
        parts: 0,
    };
    assert_eq!(
        p.describe(),
        "Downloading video (1 of 2): 45 MB of 120 MB, 3.1 MB/s, about 25 s left"
    );
    let a = DlProgress {
        stream: 2,
        downloaded_bytes: None,
        total_bytes: None,
        speed_bps: None,
        eta_secs: None,
        ..p
    };
    assert_eq!(a.describe(), "Downloading audio (2 of 2)");
    let one = DlProgress {
        streams: 1,
        eta_secs: Some(200.0),
        ..p
    };
    assert_eq!(
        one.describe(),
        "Downloading video: 45 MB of 120 MB, 3.1 MB/s, about 3 min left"
    );
    assert_eq!(
        DlProgress { merging: true, ..p }.describe(),
        "Merging video and audio into one file"
    );
    assert_eq!(format_bytes(999), "999 B");
    assert_eq!(format_bytes(120_400), "120 KB");
    assert_eq!(format_bytes(1_234_567_890), "1.2 GB");
    assert_eq!(format_eta(3725.0), "1 h 2 min");
}

#[test]
fn ytdlp_lines_are_classified() {
    use cc_core::activity::{Level, Source};
    let l = ytdlp_line("[debug] Python 3.13");
    assert_eq!(
        (l.level, l.source, l.progress),
        (Level::Debug, Source::YtDlp, false)
    );
    assert_eq!(ytdlp_line("ERROR: [youtube] x: y").level, Level::Error);
    assert_eq!(ytdlp_line("WARNING: z").level, Level::Warn);
    assert_eq!(
        ytdlp_line("[jsc:deno] Solving JS challenges").source,
        Source::Deno
    );
    assert!(ytdlp_line("[download]  45.0% of 10MiB").progress);
    assert!(!ytdlp_line("[download] Destination: x").progress);
}

#[test]
fn errors_carry_the_tool_output() {
    let e = DlError::Ytdlp("boom".into()).with_output("a\n\nb\n");
    assert_eq!(e.to_string(), "yt-dlp failed: boom");
    assert_eq!(e.output(), Some("a\nb"));
    assert_eq!(e.base(), &DlError::Ytdlp("boom".into()));
    assert_eq!(
        DlError::Ytdlp("x".into()).with_output(" \n"),
        DlError::Ytdlp("x".into())
    );
    assert_eq!(DlError::Cancelled.with_output("x"), DlError::Cancelled);
    // Attaching twice keeps one layer.
    let twice = e.clone().with_output("c");
    assert_eq!(twice.output(), Some("c"));
    assert_eq!(twice.base(), e.base());
}

#[test]
fn removal_is_retried_a_bounded_number_of_times() {
    use std::cell::Cell;
    use std::io::{Error, ErrorKind};
    let calls = Cell::new(0);
    let locked = || {
        calls.set(calls.get() + 1);
        if calls.get() < 3 {
            Err(Error::new(ErrorKind::PermissionDenied, "in use"))
        } else {
            Ok(())
        }
    };
    assert!(retry_remove(5, Duration::from_millis(1), locked).is_ok());
    assert_eq!(calls.get(), 3);

    calls.set(0);
    let stuck = || {
        calls.set(calls.get() + 1);
        Err(Error::new(ErrorKind::PermissionDenied, "in use"))
    };
    let e = retry_remove(5, Duration::from_millis(1), stuck).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PermissionDenied);
    assert_eq!(calls.get(), 5);

    calls.set(0);
    let gone = || {
        calls.set(calls.get() + 1);
        Err(Error::new(ErrorKind::NotFound, "gone"))
    };
    assert!(retry_remove(5, Duration::from_millis(1), gone).is_ok());
    assert_eq!(calls.get(), 1);
    // At most five tries with 200 ms between them: about a second.
    assert_eq!(REMOVE_RETRY_DELAY, Duration::from_millis(200));
}

#[test]
fn remove_dir_all_retry_removes_and_ignores_missing() {
    let d = tempfile::tempdir().unwrap();
    let work = d.path().join("work");
    std::fs::create_dir_all(work.join(".tmp")).unwrap();
    std::fs::write(work.join("x.part"), b"x").unwrap();
    remove_dir_all_retry(&work).unwrap();
    assert!(!work.exists());
    remove_dir_all_retry(&work).unwrap();
    remove_file_retry(&work.join("nope")).unwrap();
}

/// A fake yt-dlp that logs each run to `log` and prints `version`.
#[cfg(unix)]
fn fake_ytdlp(path: &Path, log: &Path, version: &str) {
    use std::os::unix::fs::PermissionsExt;
    let script = format!(
        "#!/bin/sh\necho \"$0\" >> '{}'\necho {version}\n",
        log.display()
    );
    std::fs::write(path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A bundled onedir folder: launcher (logs each run to `log`), `_internal/`, manifest.
#[cfg(unix)]
fn fake_bundle(dir: &Path, log: &Path, version: &str, zip_sha: &str) {
    std::fs::create_dir_all(dir.join("_internal")).unwrap();
    std::fs::write(dir.join("_internal/base_library.zip"), "lib").unwrap();
    fake_ytdlp(&launcher_in(dir), log, version);
    std::fs::write(
        dir.join("clipcutter-bundle.json"),
        format!(
            r#"{{"version":"{version}","asset":"x.zip","sha256":"{zip_sha}","launcher":"{}"}}"#,
            launcher_name()
        ),
    )
    .unwrap();
}

#[cfg(unix)]
#[test]
fn ytdlp_version_runs_once_per_start() {
    let d = tempfile::tempdir().unwrap();
    let log = d.path().join("runs");
    let runs = || {
        std::fs::read_to_string(&log)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    };
    let bundled = d.path().join("bundle");
    let data = d.path().join("data");
    fake_bundle(&bundled, &log, "2026.01.01", "aa");
    // The copy mode (Windows, Linux); macOS runs the bundle itself, tested elsewhere.
    // A new process forgets what it read.
    let restart = || version_memo().clear();

    // First start: the folder is copied and run once; the version display reuses that.
    let copy = ensure_ytdlp(&bundled, &data, RunFrom::Copy).unwrap();
    assert_eq!(copy, data.join("yt-dlp/2026.01.01").join(launcher_name()));
    assert_eq!(ytdlp_version(&copy).unwrap(), "2026.01.01");
    assert_eq!(runs(), 1);

    // Every later start: one run, and never the bundled one.
    restart();
    assert_eq!(ensure_ytdlp(&bundled, &data, RunFrom::Copy).unwrap(), copy);
    assert_eq!(ytdlp_version(&copy).unwrap(), "2026.01.01");
    assert_eq!(runs(), 2);

    // App update with another bundled build: a new folder, run once.
    restart();
    std::fs::remove_dir_all(&bundled).unwrap();
    fake_bundle(&bundled, &log, "2026.12.12.1", "bb");
    let new = ensure_ytdlp(&bundled, &data, RunFrom::Copy).unwrap();
    assert_eq!(new, data.join("yt-dlp/2026.12.12.1").join(launcher_name()));
    assert_eq!(ytdlp_version(&new).unwrap(), "2026.12.12.1");
    assert_eq!(runs(), 3);
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(!logged.contains(&bundled.display().to_string()), "{logged}");
    // The old folder is gone once the new one ran.
    assert!(!data.join("yt-dlp/2026.01.01").exists());
}

#[test]
fn latest_release_json_is_read_from_tag_name_only() {
    let json = r#"{"url":"https://api.github.com/repos/yt-dlp/yt-dlp/releases/1","tag_name":"2026.12.12",
        "name":"yt-dlp 2026.12.12","prerelease":false,"assets":[{"name":"yt-dlp","size":3}],"body":"Changelog"}"#;
    assert_eq!(parse_latest_release(json).unwrap(), "2026.12.12");
    assert_eq!(
        parse_latest_release(r#"{"tag_name":" 2026.12.12.232415 "}"#).unwrap(),
        "2026.12.12.232415"
    );
    // Only tag_name counts: a version in `name` does not.
    let bad = [
        r#"{"name":"2026.12.12"}"#,
        r#"{"tag_name":null}"#,
        r#"{"tag_name":"v2026.12.12"}"#,
        r#"{"tag_name":"2026.12"}"#,
        r#"{"tag_name":"latest"}"#,
        r#"{"tag_name":"2026.12.12; rm -rf /"}"#,
        r#"{"tag_name":12}"#,
        r#"{"message":"API rate limit exceeded for 1.2.3.4.","documentation_url":"https://docs.github.com/rest"}"#,
        r#"[]"#,
        "",
        "<html>Not JSON</html>",
    ];
    for b in bad {
        match parse_latest_release(b) {
            Err(DlError::Network(m)) => assert!(!m.contains("https://"), "{m}"),
            r => panic!("{b:?} gave {r:?}"),
        }
    }
    // Text from the network is shortened in the message.
    let long = format!(r#"{{"tag_name":"{}"}}"#, "x".repeat(5000));
    let Err(e) = parse_latest_release(&long) else {
        panic!()
    };
    assert!(e.to_string().len() < 200, "{e}");
}

#[test]
fn newer_versions() {
    assert!(is_newer("2026.12.12", "2026.11.01"));
    assert!(is_newer("2027.01.02", "2026.12.31"));
    assert!(is_newer("2026.12.12.1", "2026.12.12"));
    assert!(!is_newer("2026.12.12", "2026.12.12"));
    assert!(!is_newer("2026.11.01", "2026.12.12"));
    // A nightly copy is newer than the stable release of the same day.
    assert!(!is_newer("2026.12.12", "2026.12.12.232415"));
    // Numbers, not text: 10 > 9.
    assert!(is_newer("2026.10.01", "2026.9.30"));
    assert!(!is_newer("garbage", "2026.12.12"));
    assert!(!is_newer("2026.12.12", "unknown"));
}

#[test]
fn http_statuses_become_plain_errors() {
    for (s, want) in [
        (403, "limiting"),
        (429, "limiting"),
        (404, "404"),
        (301, "redirect"),
        (500, "HTTP 500"),
    ] {
        let e = latest::status_error(s);
        assert!(matches!(e, DlError::Network(_)));
        assert!(e.to_string().contains(want), "{s}: {e}");
    }
}

fn section(a: u64, b: u64, to_end: bool) -> Section {
    Section {
        start: Duration::from_millis(a),
        end: Duration::from_millis(b),
        to_end,
    }
}

#[test]
fn section_specs() {
    assert_eq!(section_spec(&section(595_000, 725_000, false)), "*595-725");
    assert_eq!(
        section_spec(&section(56_237, 67_001, false)),
        "*56.237-67.001"
    );
    assert_eq!(section_spec(&section(0, 15_500, false)), "*0-15.5");
    assert_eq!(
        section_spec(&section(7_185_000, 7_200_000, true)),
        "*7185-inf"
    );
}

#[test]
fn download_args_for_sections() {
    let u = url();
    let ff = Path::new("/opt/ff/ffmpeg");
    let whole = strs(&download_args(
        ff,
        None,
        Input::Url(&u),
        Path::new("/tmp/w"),
        &[],
    ));
    let parts = [
        section(5_000, 25_000, false),
        section(4_995_000, 5_015_500, true),
    ];
    let a = strs(&download_args(
        ff,
        None,
        Input::Url(&u),
        Path::new("/tmp/w"),
        &parts,
    ));
    assert_safe(&a);
    let after = |flag: &str| a[a.iter().position(|x| x == flag).unwrap() + 1].clone();
    // One file per section, named from the id and the section's start only.
    assert_eq!(after("--output"), "%(id)s.%(section_start)s.%(ext)s");
    let specs: Vec<&String> = a
        .windows(2)
        .filter(|w| w[0] == "--download-sections")
        .map(|w| &w[1])
        .collect();
    assert_eq!(specs, ["*5-25", "*4995-inf"]);
    assert_eq!(after("--downloader-args"), SECTION_FFMPEG_ARGS);
    assert!(a.contains(&PRINT_PART.to_string()) && !a.contains(&PRINT_FILE.to_string()));
    // No re-encode at the cuts: the pipeline cuts exactly anyway.
    assert!(!a.iter().any(|x| x.contains("force-keyframes")));
    // Every safety flag of the whole-video download is still there, the input last.
    for f in whole.iter().filter(|x| x.starts_with("--")) {
        assert!(a.contains(f), "missing {f}");
    }
    assert_eq!(a[a.len() - 2..], whole[whole.len() - 2..]);
    assert_eq!(after("-f"), FORMAT);
}

#[test]
fn part_lines_and_ffmpeg_progress() {
    assert_eq!(
        parse_part_line("CCPART 300.5 /w/dQw4w9WgXcQ.300.5.mp4"),
        Some((300.5, PathBuf::from("/w/dQw4w9WgXcQ.300.5.mp4")))
    );
    assert_eq!(
        parse_part_line("CCPART 0 /w/a b.mp4"),
        Some((0.0, PathBuf::from("/w/a b.mp4")))
    );
    assert_eq!(parse_part_line("CCPART NA /w/x.mp4"), None);
    assert_eq!(parse_part_line("CCFILE /w/x.mp4"), None);
    assert_eq!(
        ffmpeg_progress_key("out_time_us=1500000"),
        Some(("out_time_us", "1500000"))
    );
    assert_eq!(
        ffmpeg_progress_key("stream_0_0_q=-1.0"),
        Some(("stream_0_0_q", "-1.0"))
    );
    assert_eq!(ffmpeg_progress_key("speed= 292x"), Some(("speed", "292x")));
    assert_eq!(ffmpeg_progress_key("[download] x=1"), None);
    assert_eq!(ffmpeg_progress_key("WARNING: a=b"), None);
}

#[test]
fn parts_progress_is_weighted_by_length() {
    let t0 = std::time::Instant::now();
    // 30 s and 10 s.
    let mut t = PartsTracker::new(&[section(0, 30_000, false), section(100_000, 110_000, false)]);
    assert_eq!(t.announce(), 1);
    assert_eq!(t.progress().describe(), "Downloading part 1 of 2");
    assert_eq!(t.update("out_time_us", "15000000", t0), Some(0.375));
    t.update("total_size", "1000000", t0);
    t.update("total_size", "3000000", t0 + Duration::from_secs(1));
    t.update("speed", "5x", t0);
    let p = t.progress();
    assert_eq!(
        (p.part, p.parts, p.downloaded_bytes),
        (1, 2, Some(3_000_000))
    );
    assert_eq!(p.speed_bps, Some(2_000_000.0));
    // 25 s of media left at 5x.
    assert_eq!(p.eta_secs, Some(5.0));
    assert_eq!(
        p.describe(),
        "Downloading part 1 of 2: 3.0 MB, 2.0 MB/s, about 5 s left"
    );
    // Going back (a repeated line) does not move the fraction back.
    assert_eq!(t.update("out_time_us", "1000000", t0), None);
    assert_eq!(t.update("progress", "continue", t0), None);
    assert_eq!(t.update("progress", "end", t0), Some(0.75));
    assert_eq!(t.progress().downloaded_bytes, None);
    assert_eq!(t.announce(), 2);
    assert_eq!(t.update("out_time_us", "5000000", t0), Some(0.875));
    // Never 1 before the files are in, also with times past the part's end.
    assert_eq!(t.update("out_time_us", "99000000", t0), Some(0.99));
    assert_eq!(t.progress().part, 2);
    // More runs than parts (yt-dlp retrying) stay on the last part.
    t.update("progress", "end", t0);
    t.update("progress", "end", t0);
    assert_eq!(t.announce(), 2);
    assert_eq!(t.announce(), 2);
    assert_eq!(t.progress().part, 2);
    assert_eq!(t.update("out_time_us", "1", t0), None);
    let p = t.progress();
    assert!(p.fraction <= 0.99 && p.eta_secs.is_none_or(|e| e.is_finite() && e >= 0.0));
}

/// stdout (yt-dlp's CCFMT line) and stderr (ffmpeg's progress) are read by separate
/// threads, so the CCFMT line of a part can be handled before or after ffmpeg's lines
/// around it. Either order gives the same part numbers and a fraction that never goes
/// back or past 1.
#[test]
fn parts_progress_does_not_depend_on_the_order_of_stdout_and_stderr() {
    let t0 = std::time::Instant::now();
    let secs = [section(0, 10_000, false), section(60_000, 70_000, false)];
    let part = |t: &mut PartsTracker, out: &str| {
        let mut seen = vec![];
        for (k, v) in [
            ("out_time_us", "0"),
            ("out_time_us", out),
            ("progress", "end"),
        ] {
            t.update(k, v, t0);
            seen.push((t.progress().part, t.progress().fraction));
        }
        seen
    };
    // ffmpeg's lines of part 1 before yt-dlp's first CCFMT, part 1's last lines after
    // the CCFMT of part 2.
    let mut late = PartsTracker::new(&secs);
    let a = part(&mut late, "10000000");
    assert_eq!(late.announce(), 1);
    assert_eq!(late.announce(), 2);
    let b = part(&mut late, "10000000");
    // The usual order.
    let mut usual = PartsTracker::new(&secs);
    usual.announce();
    let c = part(&mut usual, "10000000");
    usual.announce();
    let d = part(&mut usual, "10000000");
    assert_eq!((a.clone(), b.clone()), (c, d));
    assert_eq!(a[1], (1, 0.5));
    assert_eq!(b[1], (2, 0.99));
    let all: Vec<f32> = a.iter().chain(&b).map(|x| x.1).collect();
    assert!(all.windows(2).all(|w| w[0] <= w[1]), "{all:?}");
    assert!(all.iter().all(|f| f.is_finite() && (0.0..=1.0).contains(f)));
}
