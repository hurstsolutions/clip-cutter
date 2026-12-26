//! `cc-cli`: run one ClipCutter job headless, with the same runner and
//! pipeline as the desktop app (`cc_job::job::run_job` + `ToolPipeline`).
//!
//! ```text
//! cc-cli --url URL [--ranges TEXT] [--mode separate|joined] [--fade-in] [--fade-out]
//!        [--between] [--dissolve SECS] --out DIR
//!        [--ytdlp PATH] [--ffmpeg PATH] [--ffprobe PATH] [--deno PATH]
//!        [--temp DIR] [--cancel-at STAGE[:PERCENT]] [--load-first]
//! ```
//!
//! In `--ranges`, a literal `\n` (backslash, n) also separates lines. Tool
//! paths default to the sidecar names next to this executable. `--temp` is the
//! parent of the private work folder (default: the OS temp dir).
//! `--cancel-at` requests cancel (like the app's Cancel button) as soon as a
//! progress event of that stage at or above PERCENT is seen (for testing).
//! `--load-first` looks the video up before the job, as the app's Load button does, so the
//! job reuses that look-up (one YouTube extraction per video, DESIGN.md "Pipeline").
//!
//! Prints one line per progress event, then `details: <raw error>` if any, then
//! `output: <path>` per file.
//! Exit status: 0 done, 1 error, 2 bad arguments, 3 cancelled.
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use cc_core::OutputMode;
use cc_job::job::{self, JobEnv, JobRequest, ProgressEvent, Stage};
use cc_job::paths::{exe_dir, sidecar_path};
use cc_job::pipeline::{Sidecars, ToolPipeline};

const USAGE: &str = "usage: cc-cli --url URL [--ranges TEXT] [--mode separate|joined] \
[--fade-in] [--fade-out] [--between] [--dissolve SECS] --out DIR \
[--ytdlp PATH] [--ffmpeg PATH] [--ffprobe PATH] [--deno PATH] [--temp DIR] \
[--cancel-at STAGE[:PERCENT]] [--load-first] [--sections-only]";

#[derive(Debug, Default)]
struct Args {
    url: Option<String>,
    ranges: String,
    mode: Option<OutputMode>,
    fade_in: bool,
    fade_out: bool,
    between: bool,
    dissolve: Option<f64>,
    out: Option<PathBuf>,
    ytdlp: Option<PathBuf>,
    ffmpeg: Option<PathBuf>,
    ffprobe: Option<PathBuf>,
    deno: Option<PathBuf>,
    temp: Option<PathBuf>,
    cancel_at: Option<(Stage, f64)>,
    load_first: bool,
    sections_only: bool,
}

fn parse_stage(s: &str) -> Option<Stage> {
    Some(match s {
        "info" => Stage::Info,
        "download" => Stage::Download,
        "probe" => Stage::Probe,
        "process" => Stage::Process,
        _ => return None,
    })
}

fn parse_args(argv: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = argv.into_iter();
    while let Some(flag) = it.next() {
        let mut val = || it.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--url" => a.url = Some(val()?),
            "--ranges" => a.ranges = val()?.replace("\\n", "\n"),
            "--mode" => {
                a.mode = Some(match val()?.as_str() {
                    "separate" => OutputMode::Separate,
                    "joined" => OutputMode::Joined,
                    m => return Err(format!("--mode must be separate or joined, not {m}")),
                })
            }
            "--fade-in" => a.fade_in = true,
            "--fade-out" => a.fade_out = true,
            "--between" => a.between = true,
            "--dissolve" => {
                let v = val()?;
                a.dissolve = Some(
                    v.parse()
                        .map_err(|_| format!("--dissolve: not a number: {v}"))?,
                )
            }
            "--out" => a.out = Some(val()?.into()),
            "--ytdlp" => a.ytdlp = Some(val()?.into()),
            "--ffmpeg" => a.ffmpeg = Some(val()?.into()),
            "--ffprobe" => a.ffprobe = Some(val()?.into()),
            "--deno" => a.deno = Some(val()?.into()),
            "--temp" => a.temp = Some(val()?.into()),
            "--cancel-at" => {
                let v = val()?;
                let (s, p) = v.split_once(':').unwrap_or((&v, "0"));
                let stage = parse_stage(s).ok_or_else(|| format!("--cancel-at: bad stage {s}"))?;
                let pct = p
                    .parse()
                    .map_err(|_| format!("--cancel-at: bad percent {p}"))?;
                a.cancel_at = Some((stage, pct));
            }
            "--load-first" => a.load_first = true,
            // Download only the parts the ranges need (the app's "Download only the selected
            // parts" option).
            "--sections-only" => a.sections_only = true,
            "-h" | "--help" => return Err(String::new()),
            f => return Err(format!("unknown argument: {f}")),
        }
    }
    Ok(a)
}

fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

fn tools(a: &Args) -> Result<Sidecars, String> {
    let dir = exe_dir().unwrap_or_default();
    let pick = |p: &Option<PathBuf>, name: &str| {
        absolute(&p.clone().unwrap_or_else(|| sidecar_path(&dir, name)))
    };
    let t = Sidecars {
        // The bundled onedir folder next to the executable (dev builds), as the app has it.
        ytdlp: absolute(&a.ytdlp.clone().unwrap_or_else(|| {
            cc_download::launcher_in(&cc_job::pipeline::bundled_ytdlp_dir(&dir, &dir))
        })),
        ytdlp_updatable: false,
        ytdlp_problem: None,
        ffmpeg: pick(&a.ffmpeg, "ffmpeg"),
        ffprobe: pick(&a.ffprobe, "ffprobe"),
        deno: Some(pick(&a.deno, "deno")).filter(|p| a.deno.is_some() || p.is_file()),
    };
    for p in [&t.ytdlp, &t.ffmpeg, &t.ffprobe].into_iter().chain(&t.deno) {
        if !p.is_file() {
            return Err(format!("tool not found: {}", p.display()));
        }
    }
    Ok(t)
}

fn line(e: &ProgressEvent) -> String {
    let stage = format!("{:?}", e.stage).to_lowercase();
    let clip = match (e.clip, e.clip_count) {
        (Some(c), Some(n)) => format!(" clip {c}/{n}"),
        _ => String::new(),
    };
    format!("[{stage}] {:5.1}%{clip} {}", e.percent, e.message)
}

fn main() -> ExitCode {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("cc-cli: {e}");
            }
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let (Some(url), Some(out)) = (args.url.clone(), args.out.clone()) else {
        eprintln!("cc-cli: --url and --out are required\n{USAGE}");
        return ExitCode::from(2);
    };
    let tools = match tools(&args) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("cc-cli: {e}");
            return ExitCode::from(2);
        }
    };
    // Same checks as the app's start_job command.
    let request = JobRequest {
        url,
        ranges_text: args.ranges.clone(),
        mode: args.mode.unwrap_or(OutputMode::Separate),
        fade_in: args.fade_in,
        fade_out: args.fade_out,
        between: args.between,
        dissolve_secs: args.dissolve.unwrap_or(job::DEFAULT_DISSOLVE),
        output_dir: absolute(&out).to_string_lossy().into_owned(),
        sections_only: args.sections_only,
    };
    let checked = match job::check_request(&request)
        .and_then(|c| {
            cc_download::validate_url(&c.url).map_err(|e| e.to_string())?;
            Ok(c)
        })
        .and_then(|c| {
            cc_core::parse_ranges(
                &c.ranges_text,
                Some(std::time::Duration::from_secs(100 * 3600)),
            )
            .map_err(|e| e.to_string())?;
            Ok(c)
        }) {
        Ok(c) => c,
        Err(e) => {
            println!("[error] {e}");
            return ExitCode::from(1);
        }
    };

    let cancel = Arc::new(AtomicBool::new(false));
    let temp_parent = args.temp.clone().unwrap_or_else(std::env::temp_dir);
    // Removed with its files when it goes out of scope at the end of main.
    let info_cache = Arc::new(cc_download::InfoCache::new(&temp_parent));
    if args.load_first {
        let mut log = |l: cc_core::activity::ActivityLine| {
            eprintln!(
                "{}",
                cc_job::activity::ActivityEvent::new(None, l).log_line()
            );
        };
        let loaded = cc_download::validate_url(&checked.url)
            .map_err(|e| e.to_string())
            .and_then(|u| {
                ToolPipeline::fetch_and_keep(&tools, Some(&info_cache), &u, &cancel, &mut log)
                    .map_err(|e| e.to_string())
            });
        match loaded {
            Ok(info) => println!("[load] {}", info.title),
            Err(e) => {
                println!("[error] {e}");
                return ExitCode::from(1);
            }
        }
    }
    let pipeline = ToolPipeline {
        tools,
        info_cache: Some(info_cache.clone()),
    };
    let cancel_at = args.cancel_at;
    let flag = cancel.clone();
    let mut emit = |e: ProgressEvent| {
        println!("{}", line(&e));
        if let Some((stage, pct)) = cancel_at {
            if e.stage == stage && e.percent >= pct && !flag.swap(true, Ordering::SeqCst) {
                println!("cancel requested");
            }
        }
    };
    let mut on_output = |_: &Path| {};
    // The activity log, as the app writes it to its log file, on stderr.
    let mut activity = |l: cc_core::activity::ActivityLine| {
        eprintln!(
            "{}",
            cc_job::activity::ActivityEvent::new(Some(1), l).log_line()
        );
    };
    let mut env = JobEnv {
        id: 1,
        cancel,
        temp_parent,
        emit: &mut emit,
        on_output: &mut on_output,
        activity: &mut activity,
    };
    let last = job::run_job(&pipeline, &checked, &mut env);
    println!("{}", line(&last));
    if let Some(d) = &last.details {
        println!("details: {d}");
    }
    for o in &last.outputs {
        println!("output: {o}");
    }
    match last.stage {
        Stage::Done => ExitCode::SUCCESS,
        Stage::Cancelled => ExitCode::from(3),
        _ => ExitCode::from(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(v: &[&str]) -> Result<Args, String> {
        parse_args(v.iter().map(|s| s.to_string()))
    }

    #[test]
    fn parses_flags() {
        let a = p(&[
            "--url",
            "u",
            "--ranges",
            "0:01-0:02\\n3-4",
            "--mode",
            "joined",
            "--fade-in",
            "--between",
            "--dissolve",
            "1.5",
            "--out",
            "/o",
            "--cancel-at",
            "process:60",
            "--sections-only",
        ])
        .unwrap();
        assert!(a.sections_only);
        assert!(!p(&["--url", "u"]).unwrap().sections_only);
        assert_eq!(a.ranges, "0:01-0:02\n3-4");
        assert_eq!(a.mode, Some(OutputMode::Joined));
        assert!(a.fade_in && a.between && !a.fade_out);
        assert_eq!(a.dissolve, Some(1.5));
        assert_eq!(a.cancel_at, Some((Stage::Process, 60.0)));
        assert!(p(&["--mode", "both"]).is_err());
        assert!(p(&["--dissolve"]).is_err());
        assert!(p(&["--bogus"]).is_err());
        assert!(p(&["--cancel-at", "done"]).is_err());
    }
}
