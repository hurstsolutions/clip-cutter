//! The diagnostics report (DESIGN.md "Tauri commands", `diagnostics`) and the facts about
//! the system it and the startup log line need. No Tauri types, so it can be tested.
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cc_core::activity::{clean_text, elapsed_text};
use cc_download::{run_check, version_check, VersionCheck};

/// How long one tool may take to answer `--version` in the report.
const VERSION_WAIT: Duration = Duration::from_secs(60);
/// System commands (sw_vers, xattr, reg) answer at once.
const SYSTEM_WAIT: Duration = Duration::from_secs(10);
/// Log lines at the end of the report.
pub const REPORT_LOG_LINES: usize = 100;

/// "macOS 14.5 (23F79)", "Windows 10.0.22631", "Ubuntu 24.04.1 LTS".
pub fn os_description() -> String {
    #[cfg(target_os = "macos")]
    {
        let ask = |arg: &str| {
            run_check(
                Path::new("/usr/bin/sw_vers"),
                &[OsString::from(arg)],
                SYSTEM_WAIT,
                "reading the macOS version",
            )
            .result
            .ok()
        };
        match (ask("-productVersion"), ask("-buildVersion")) {
            (Some(v), Some(b)) => format!("macOS {v} ({b})"),
            (Some(v), None) => format!("macOS {v}"),
            _ => "macOS (version unknown)".into(),
        }
    }
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let reg = Path::new(&root).join("System32").join("reg.exe");
        let key = r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion";
        let value = |name: &str| -> Option<String> {
            // `reg query` prints a blank line first; run_check keeps the first non-empty one,
            // which is the key, so read the whole output instead.
            let mut cmd = std::process::Command::new(&reg);
            cmd.args(["query", key, "/v", name])
                .stdin(std::process::Stdio::null());
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            let out = cmd.output().ok()?;
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.lines()
                .find(|l| l.trim_start().starts_with(name))
                .and_then(|l| l.split_once("REG_SZ"))
                .map(|(_, v)| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let product = value("ProductName").unwrap_or_else(|| "Windows".into());
        match (value("DisplayVersion"), value("CurrentBuild")) {
            (Some(d), Some(b)) => format!("Windows ({product}) {d}, build {b}"),
            (None, Some(b)) => format!("Windows ({product}), build {b}"),
            _ => "Windows (version unknown)".into(),
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|t| {
                t.lines()
                    .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                    .map(|v| v.trim_matches('"').to_string())
            })
            .unwrap_or_else(|| std::env::consts::OS.to_string())
    }
}

/// What the processor and the app's own code are.
#[derive(Debug, Clone, PartialEq)]
pub struct Cpu {
    /// The architecture the app was built for (x86_64, aarch64).
    pub app_arch: &'static str,
    /// macOS: whether this process runs translated by Rosetta (`sysctl.proc_translated`);
    /// `None` where it cannot be told or does not apply.
    pub rosetta: Option<bool>,
    /// macOS: true on Apple Silicon (`hw.optional.arm64`).
    pub apple_silicon: Option<bool>,
    /// The processor's name, where the OS says it.
    pub brand: Option<String>,
}

#[cfg(target_os = "macos")]
fn sysctl_int(name: &std::ffi::CStr) -> Result<i32, i32> {
    let mut v: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    // SAFETY: `v` and `size` are valid for writes and `size` is the size of `v`; no new
    // value is set (null, 0).
    let r = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut v as *mut libc::c_int).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if r == 0 {
        Ok(v)
    } else {
        Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
    }
}

#[cfg(target_os = "macos")]
fn sysctl_string(name: &std::ffi::CStr) -> Option<String> {
    let mut buf = [0u8; 256];
    let mut size = buf.len();
    // SAFETY: `buf` is valid for `size` bytes; no new value is set.
    let r = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if r != 0 {
        return None;
    }
    let s = &buf[..size.min(buf.len())];
    let s = s.split(|&b| b == 0).next().unwrap_or(s);
    Some(String::from_utf8_lossy(s).trim().to_string()).filter(|s| !s.is_empty())
}

pub fn cpu() -> Cpu {
    #[cfg(target_os = "macos")]
    {
        // Asked in this process: a child `sysctl` could run natively even when the app is
        // translated, and would answer for itself. ENOENT means the Mac has no Rosetta (Intel).
        let rosetta = match sysctl_int(c"sysctl.proc_translated") {
            Ok(v) => Some(v == 1),
            Err(e) if e == libc::ENOENT => Some(false),
            Err(_) => None,
        };
        Cpu {
            app_arch: std::env::consts::ARCH,
            rosetta,
            apple_silicon: Some(sysctl_int(c"hw.optional.arm64").is_ok_and(|v| v == 1)),
            brand: sysctl_string(c"machdep.cpu.brand_string"),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        Cpu {
            app_arch: std::env::consts::ARCH,
            rosetta: None,
            apple_silicon: None,
            brand: None,
        }
    }
}

impl Cpu {
    pub fn describe(&self) -> String {
        let mut s = format!("app built for {}", self.app_arch);
        match self.apple_silicon {
            Some(true) => s.push_str(", Apple Silicon Mac"),
            Some(false) => s.push_str(", Intel Mac"),
            None => {}
        }
        if let Some(b) = &self.brand {
            s.push_str(&format!(" ({b})"));
        }
        match self.rosetta {
            Some(true) => s.push_str(", running translated by Rosetta"),
            Some(false) if cfg!(target_os = "macos") => s.push_str(", not translated"),
            None if cfg!(target_os = "macos") => s.push_str(", Rosetta: unknown"),
            _ => {}
        }
        s
    }
}

/// The macOS quarantine attribute of `path` (`xattr -p com.apple.quarantine`): its value,
/// "none", or why it could not be read. Elsewhere: "n/a".
pub fn quarantine(path: &Path) -> String {
    if !cfg!(target_os = "macos") {
        return "n/a".into();
    }
    if !path.exists() {
        return "n/a (file missing)".into();
    }
    let r = run_check(
        Path::new("/usr/bin/xattr"),
        &[
            OsString::from("-p"),
            OsString::from("com.apple.quarantine"),
            path.as_os_str().to_owned(),
        ],
        SYSTEM_WAIT,
        "reading the quarantine attribute",
    );
    match r.result {
        Ok(v) => v,
        Err(e) if e.contains("No such xattr") || e.contains("code 1") => "none".into(),
        Err(e) => format!("could not read ({e})"),
    }
}

/// `<x>.app` for an executable inside `<x>.app/Contents/MacOS/`.
pub fn app_bundle(exe_dir: &Path) -> Option<PathBuf> {
    let contents = exe_dir.parent()?;
    let bundle = contents.parent()?;
    (exe_dir.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension().is_some_and(|e| e == "app"))
    .then(|| bundle.to_path_buf())
}

/// Where everything is, for the report.
pub struct Places {
    pub exe_dir: PathBuf,
    /// Tauri's resource folder, with the bundled yt-dlp folder.
    pub resource_dir: PathBuf,
    pub data_dir: Option<PathBuf>,
    pub log_dir: Option<PathBuf>,
    /// Whether the yt-dlp copy may be run now (not while it is being updated or replaced).
    pub may_run_copy: bool,
    /// The last "is a newer yt-dlp out?" check, if any.
    pub update_check: Option<crate::state::UpdateCheck>,
    /// The yt-dlp the app runs now and, if it is the bundled one, why (`None`: the tools
    /// are not located yet).
    pub running_ytdlp: Option<(PathBuf, Option<String>)>,
}

/// "yt-dlp latest release: 2026.12.12 (checked <ISO time>, update available: no)".
fn update_check_line(c: Option<&crate::state::UpdateCheck>) -> String {
    let Some(c) = c else {
        return "yt-dlp latest release: not checked yet".into();
    };
    let when = cc_job::activity::iso_utc(c.checked_at);
    let note = c
        .error
        .as_deref()
        .map(|e| format!("; {e}"))
        .unwrap_or_default();
    match &c.latest {
        Some(l) => format!(
            "yt-dlp latest release: {l} (checked {when}, update available: {}{note})",
            yes(c.update_available)
        ),
        None => format!("yt-dlp latest release: unknown (check at {when} failed{note})"),
    }
}

fn yes(b: bool) -> &'static str {
    if b {
        "yes"
    } else {
        "no"
    }
}

fn check_line(name: &str, path: &Path, check: Option<&VersionCheck>, note: &str) -> String {
    let what = match check {
        _ if !path.is_file() => "missing".to_string(),
        None => format!("not run ({note})"),
        Some(c) => match &c.result {
            Ok(v) => format!("{v} (answered in {})", elapsed_text(c.elapsed)),
            Err(e) => format!("FAILED after {}: {e}", elapsed_text(c.elapsed)),
        },
    };
    format!("  {name}: {} -> {what}", path.display())
}

/// Whether two files have the same bytes.
fn same_file_contents(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::io::Read;
    let (ma, mb) = (std::fs::metadata(a)?, std::fs::metadata(b)?);
    if ma.len() != mb.len() {
        return Ok(false);
    }
    let (mut fa, mut fb) = (std::fs::File::open(a)?, std::fs::File::open(b)?);
    let (mut ba, mut bb) = (vec![0u8; 64 * 1024], vec![0u8; 64 * 1024]);
    loop {
        let n = fa.read(&mut ba)?;
        if n == 0 {
            return Ok(true);
        }
        fb.read_exact(&mut bb[..n])?;
        if ba[..n] != bb[..n] {
            return Ok(false);
        }
    }
}

/// The plain-text report. Every line is cleaned like the activity log (home as `~`, no URLs
/// other than canonical video URLs, at most 500 characters).
pub fn report(places: &Places, app_version: &str, log_lines: &[String]) -> String {
    let exe = |name: &str| cc_job::paths::sidecar_path(&places.exe_dir, name);
    let bundle_dir = cc_job::pipeline::bundled_ytdlp_dir(&places.exe_dir, &places.resource_dir);
    let bundled = cc_download::launcher_in(&bundle_dir);
    let ffmpeg = exe("ffmpeg");
    let ffprobe = exe("ffprobe");
    let deno = exe("deno");
    let active = places
        .data_dir
        .as_deref()
        .and_then(cc_download::active_ytdlp);
    let copy = active.as_ref().map(|a| a.launcher.clone());

    // All tools answer at the same time, so a hanging one costs at most VERSION_WAIT.
    let run =
        |p: &Path, arg: &'static str| p.is_file().then(|| version_check(p, arg, VERSION_WAIT));
    let (c_copy, c_bundled, c_ffmpeg, c_ffprobe, c_deno, os, cpu) = std::thread::scope(|s| {
        let copy_run = copy.as_deref().filter(|_| places.may_run_copy);
        let h1 = s.spawn(move || copy_run.and_then(|p| run(p, "--version")));
        let h2 = s.spawn(|| run(&bundled, "--version"));
        let h3 = s.spawn(|| run(&ffmpeg, "-version"));
        let h4 = s.spawn(|| run(&ffprobe, "-version"));
        let h5 = s.spawn(|| run(&deno, "--version"));
        let h6 = s.spawn(os_description);
        let h7 = s.spawn(cpu);
        (
            h1.join().ok().flatten(),
            h2.join().ok().flatten(),
            h3.join().ok().flatten(),
            h4.join().ok().flatten(),
            h5.join().ok().flatten(),
            h6.join().unwrap_or_else(|_| "unknown".into()),
            h7.join().unwrap_or(Cpu {
                app_arch: std::env::consts::ARCH,
                rosetta: None,
                apple_silicon: None,
                brand: None,
            }),
        )
    });

    let mut out: Vec<String> = Vec::new();
    out.push("ClipCutter diagnostics".into());
    out.push(format!(
        "Made: {}",
        cc_job::activity::iso_utc(cc_job::activity::now_ms())
    ));
    out.push(format!("App: ClipCutter {app_version}"));
    out.push(format!("OS: {os}"));
    out.push(format!("CPU: {}", cpu.describe()));
    out.push(format!("App folder: {}", places.exe_dir.display()));
    if let Some(bundle) = app_bundle(&places.exe_dir) {
        let path = bundle.to_string_lossy();
        out.push(format!(
            "App translocated by macOS (runs from a read-only copy): {}",
            yes(path.contains("/AppTranslocation/"))
        ));
        out.push(format!("Quarantine (app): {}", quarantine(&bundle)));
    }
    out.push(String::new());
    out.push("Tools (time to answer --version):".into());
    let copy_note = if places.may_run_copy {
        "no app data folder"
    } else {
        "skipped: yt-dlp is being updated or prepared right now"
    };
    match &copy {
        Some(c) => out.push(check_line("yt-dlp (active)", c, c_copy.as_ref(), copy_note)),
        None => out.push("  yt-dlp (active): no version folder yet".into()),
    }
    out.push(check_line(
        "yt-dlp (bundled)",
        &bundled,
        c_bundled.as_ref(),
        "",
    ));
    out.push(check_line("ffmpeg", &ffmpeg, c_ffmpeg.as_ref(), ""));
    out.push(check_line("ffprobe", &ffprobe, c_ffprobe.as_ref(), ""));
    out.push(if deno.is_file() {
        check_line("deno", &deno, c_deno.as_ref(), "")
    } else {
        format!("  deno: not bundled ({})", deno.display())
    });
    out.push(update_check_line(places.update_check.as_ref()));
    out.push(match &places.running_ytdlp {
        None => "yt-dlp the app runs: not located yet".into(),
        Some((p, None)) => format!("yt-dlp the app runs: {}", p.display()),
        Some((p, Some(why))) => format!(
            "yt-dlp the app runs: {} (the bundled copy, because the version folder failed: {why})",
            p.display()
        ),
    });
    out.push(String::new());
    match (&active, &places.data_dir) {
        (Some(a), _) => {
            out.push(format!(
                "yt-dlp active version folder: {} (version {}, from {}, has run since it was installed: {})",
                a.dir.display(),
                if a.version.is_empty() { "unknown" } else { &a.version },
                a.origin.describe(),
                yes(a.confirmed)
            ));
            if let Some(p) = &a.previous {
                out.push(format!(
                    "yt-dlp previous version folder (kept until the active one has run): {p}"
                ));
            }
            let root = cc_download::store_root(places.data_dir.as_deref().unwrap_or(Path::new("")));
            let mut others: Vec<String> = std::fs::read_dir(&root)
                .map(|r| {
                    r.flatten()
                        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
            others.sort();
            out.push(format!(
                "yt-dlp folders in the app data folder: {}",
                others.join(", ")
            ));
            let folder_ok = tempfile::Builder::new()
                .prefix(".clipcutter-diag-")
                .tempfile_in(&root)
                .is_ok();
            out.push(format!("yt-dlp folder writable: {}", yes(folder_ok)));
            out.push(format!(
                "yt-dlp active launcher same as the bundled one: {}",
                match same_file_contents(&a.launcher, &bundled) {
                    Ok(true) => "yes".to_string(),
                    Ok(false) => "no (an update, or from another build)".into(),
                    Err(e) => format!("could not compare ({e})"),
                }
            ));
            out.push(format!(
                "Quarantine (active yt-dlp): {}",
                quarantine(&a.launcher)
            ));
        }
        (None, Some(_)) => {
            out.push("yt-dlp active version folder: none (runs the bundled copy)".into())
        }
        (None, None) => out.push("yt-dlp copy: no app data folder".into()),
    }
    out.push(format!(
        "Quarantine (bundled yt-dlp): {}",
        quarantine(&bundled)
    ));
    if let Some(d) = &places.data_dir {
        out.push(format!("App data folder: {}", d.display()));
    }
    if let Some(d) = &places.log_dir {
        out.push(format!("Log folder: {}", d.display()));
    }
    out.push(format!("Temp folder: {}", std::env::temp_dir().display()));
    out.push(String::new());
    out.push(format!(
        "Last {} log lines:",
        log_lines.len().min(REPORT_LOG_LINES)
    ));
    let start = log_lines.len().saturating_sub(REPORT_LOG_LINES);
    out.extend(log_lines[start..].iter().cloned());

    let mut text = String::new();
    for l in out {
        text.push_str(&clean_text(&l));
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_app_bundle() {
        assert_eq!(
            app_bundle(Path::new("/Applications/ClipCutter.app/Contents/MacOS")),
            Some(PathBuf::from("/Applications/ClipCutter.app"))
        );
        assert_eq!(app_bundle(Path::new("/usr/bin")), None);
    }

    #[test]
    fn cpu_text() {
        let c = Cpu {
            app_arch: "x86_64",
            rosetta: Some(true),
            apple_silicon: Some(true),
            brand: Some("Apple M2".into()),
        };
        assert_eq!(
            c.describe(),
            "app built for x86_64, Apple Silicon Mac (Apple M2), running translated by Rosetta"
        );
        assert!(cpu().describe().starts_with("app built for "));
    }

    #[cfg(unix)]
    #[test]
    fn report_lists_tools_and_log_lines() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let exe_dir = d.path().join("app");
        let data = d.path().join("data");
        let res = d.path().join("res");
        let bundle = res.join(cc_download::BUNDLE_DIR);
        std::fs::create_dir_all(&exe_dir).unwrap();
        std::fs::create_dir_all(bundle.join("_internal")).unwrap();
        let tool = |p: &Path, out: &str| {
            std::fs::write(p, format!("#!/bin/sh\necho '{out}'\n")).unwrap();
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        tool(&cc_download::launcher_in(&bundle), "2026.12.12");
        std::fs::write(
            bundle.join("clipcutter-bundle.json"),
            r#"{"version":"2026.12.12","sha256":"aa"}"#,
        )
        .unwrap();
        cc_download::ensure_updatable_copy(&bundle, &data).unwrap();
        tool(&exe_dir.join("ffmpeg"), "ffmpeg version 7.1");
        std::fs::write(
            exe_dir.join("ffprobe"),
            "#!/bin/sh\necho broken >&2\nexit 3\n",
        )
        .unwrap();
        std::fs::set_permissions(
            exe_dir.join("ffprobe"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let logs: Vec<String> = (0..150)
            .map(|i| format!("line {i} https://example.com/x"))
            .collect();
        let r = report(
            &Places {
                exe_dir: exe_dir.clone(),
                resource_dir: res.clone(),
                data_dir: Some(data.clone()),
                log_dir: None,
                may_run_copy: true,
                update_check: None,
                running_ytdlp: None,
            },
            "0.1.0",
            &logs,
        );
        assert!(r.contains("App: ClipCutter 0.1.0"), "{r}");
        assert!(
            r.contains("yt-dlp (active): ") && r.contains("-> 2026.12.12 (answered in"),
            "{r}"
        );
        assert!(
            r.contains("ffmpeg: ") && r.contains("ffmpeg version 7.1"),
            "{r}"
        );
        assert!(r.contains("ffprobe: ") && r.contains("FAILED after"), "{r}");
        assert!(r.contains("deno: not bundled"), "{r}");
        assert!(
            r.contains("yt-dlp active version folder: ")
                && r.contains("2026.12.12 (version 2026.12.12, from the app bundle, has run since it was installed: yes)"),
            "{r}"
        );
        assert!(
            r.contains("yt-dlp folders in the app data folder: 2026.12.12\n"),
            "{r}"
        );
        assert!(r.contains("yt-dlp latest release: not checked yet"), "{r}");
        assert!(r.contains("yt-dlp the app runs: not located yet\n"), "{r}");
        assert!(
            r.contains("yt-dlp active launcher same as the bundled one: yes"),
            "{r}"
        );
        assert!(r.contains("Last 100 log lines:\nline 50 <url>\n"), "{r}");
        assert!(r.ends_with("line 149 <url>\n"));
        assert!(!r.contains("example.com"));

        let r = report(
            &Places {
                exe_dir,
                resource_dir: res,
                data_dir: Some(data),
                log_dir: None,
                may_run_copy: false,
                update_check: Some(crate::state::UpdateCheck {
                    current: Some("2026.11.01".into()),
                    latest: Some("2026.12.12".into()),
                    update_available: true,
                    checked_at: 1_734_600_000_000,
                    error: None,
                }),
                running_ytdlp: Some((
                    cc_download::launcher_in(&bundle),
                    Some("yt-dlp failed: blocked".into()),
                )),
            },
            "0.1.0",
            &[],
        );
        assert!(r.contains("not run (skipped"), "{r}");
        assert!(
            r.contains("yt-dlp-onedir/yt-dlp_")
                && r.contains(
                    "(the bundled copy, because the version folder failed: yt-dlp failed: blocked)"
                ),
            "{r}"
        );
        assert!(
            r.contains("yt-dlp latest release: 2026.12.12 (checked 2024-12-19T09:20:00.000Z, update available: yes)"),
            "{r}"
        );
    }
}
