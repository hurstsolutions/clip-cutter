//! Running a child process without a shell: line streaming from stdout and
//! stderr, output caps, timeouts, cancellation and killing the whole process
//! tree (yt-dlp spawns ffmpeg, and the PyInstaller builds of yt-dlp run as a
//! bootloader plus a child).
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::DlError;

/// Longest line kept from either stream; the rest of an overlong line is dropped.
const MAX_LINE: usize = 64 * 1024;
/// How much stderr is kept for error messages.
const STDERR_TAIL: usize = 32 * 1024;
const POLL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stream {
    Stdout,
    Stderr,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// Kill the child if it runs longer than this in total.
    pub timeout: Option<Duration>,
    /// Kill the child if it prints nothing for this long.
    pub idle_timeout: Option<Duration>,
    /// Kill the child if stdout exceeds this many bytes. Lines are capped at
    /// this size too (instead of `MAX_LINE`) so a single-line JSON dump fits.
    pub max_stdout: usize,
    /// What the run does, for timeout messages ("getting the video info").
    pub step: &'static str,
}

#[derive(Debug)]
pub(crate) struct Finished {
    pub status: ExitStatus,
    pub stderr_tail: String,
    pub elapsed: Duration,
}

enum Event {
    Line(Stream, String),
    Overflow,
    Closed,
}

/// Folders with a running child of this process, counted. Holding the registry's lock
/// while deleting a folder means no child can start from it meanwhile.
fn in_use_registry() -> std::sync::MutexGuard<'static, std::collections::HashMap<PathBuf, usize>> {
    static REG: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<PathBuf, usize>>> =
        std::sync::OnceLock::new();
    REG.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Marks the folder of `program` as in use until dropped.
pub(crate) struct InUse(Option<PathBuf>);

impl InUse {
    pub(crate) fn new(program: &Path) -> Self {
        let dir = program
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .map(Path::to_path_buf);
        if let Some(d) = &dir {
            *in_use_registry().entry(d.clone()).or_default() += 1;
        }
        Self(dir)
    }
}

impl Drop for InUse {
    fn drop(&mut self) {
        if let Some(d) = &self.0 {
            let mut reg = in_use_registry();
            if let Some(n) = reg.get_mut(d) {
                *n -= 1;
                if *n == 0 {
                    reg.remove(d);
                }
            }
        }
    }
}

/// Updated yt-dlp folders and the file hashes recorded when they were installed: checked
/// before every run of a program in such a folder (store::check_files).
fn expected_files() -> std::sync::MutexGuard<
    'static,
    std::collections::HashMap<PathBuf, Arc<std::collections::BTreeMap<String, String>>>,
> {
    type Map = std::collections::HashMap<PathBuf, Arc<std::collections::BTreeMap<String, String>>>;
    static REG: std::sync::OnceLock<std::sync::Mutex<Map>> = std::sync::OnceLock::new();
    REG.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// From now on, programs in `dir` run only while its files match `files`.
pub(crate) fn expect_files(dir: &Path, files: std::collections::BTreeMap<String, String>) {
    expected_files().insert(dir.to_path_buf(), Arc::new(files));
}

/// The check for `program`, if its folder is a registered updated folder.
fn check_program_files(program: &Path) -> Result<(), String> {
    let Some(dir) = program.parent() else {
        return Ok(());
    };
    let want = expected_files().get(dir).cloned();
    match want {
        Some(w) => crate::store::check_files(dir, &w),
        None => Ok(()),
    }
}

/// Run `delete` unless a child of this process runs from `dir` or a folder inside it.
pub(crate) fn unless_in_use(dir: &Path, delete: impl FnOnce()) {
    let reg = in_use_registry();
    if reg.keys().any(|d| d.starts_with(dir)) {
        return;
    }
    delete();
    drop(reg);
}

/// Build a `Command` for `program` with the platform flags every child needs.
pub(crate) fn command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    // Dies with the app where the OS allows (cc_core::child): a force-quit must not leave
    // yt-dlp downloading.
    cc_core::child::die_with_parent(&mut cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Own process group, so cancel can kill yt-dlp together with the
        // ffmpeg it starts.
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Point the child's temp folder (and its children's) at `dir`. TMPDIR is
/// what POSIX programs and the PyInstaller bootloader read on macOS/Linux;
/// TMP and TEMP are what `GetTempPath` reads on Windows.
///
/// Why not stop yt-dlp gracefully on Windows instead: the only console
/// signal that lets a PyInstaller app clean up is CTRL_BREAK via
/// `GenerateConsoleCtrlEvent`, which needs the child in a new process group
/// *and* attached to the caller's console. The app is a GUI process without a
/// console and starts children with CREATE_NO_WINDOW, so the event cannot be
/// delivered; killing the tree is the only reliable stop.
pub(crate) fn set_temp_dir(cmd: &mut Command, dir: &Path) {
    for var in ["TMPDIR", "TMP", "TEMP"] {
        cmd.env(var, dir);
    }
}

/// Spawn, retrying briefly on ETXTBSY (a freshly copied executable can still
/// be open for writing in a child that another thread is forking).
fn spawn(cmd: &mut Command) -> io::Result<Child> {
    #[cfg(unix)]
    for _ in 0..10 {
        match cc_core::child::spawn(cmd) {
            Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) => {
                thread::sleep(Duration::from_millis(50))
            }
            other => return other,
        }
    }
    cc_core::child::spawn(cmd)
}

/// Kill the child and everything it started, then reap it.
pub(crate) fn kill_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        // The child is not reaped yet, so its pid (and process group id) can
        // not have been reused.
        if let Ok(pid) = i32::try_from(child.id()) {
            // SAFETY: plain syscall; negative pid addresses the process group
            // created by `process_group(0)` in `command`.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
    #[cfg(windows)]
    {
        // PyInstaller's onefile yt-dlp.exe runs the real program in a child
        // process; TerminateProcess on the bootloader alone would leave it
        // (and ffmpeg) running. taskkill /T kills the tree.
        use std::os::windows::process::CommandExt;
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let taskkill = Path::new(&root).join("System32").join("taskkill.exe");
        let _ = Command::new(taskkill)
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn reader<R: Read + Send + 'static>(
    mut r: R,
    which: Stream,
    max_total: Option<usize>,
    max_line: usize,
    tx: mpsc::Sender<Event>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut buf = [0u8; 8192];
        let mut line: Vec<u8> = Vec::new();
        let mut total = 0usize;
        let flush = |line: &mut Vec<u8>, tx: &mpsc::Sender<Event>| -> bool {
            let s = String::from_utf8_lossy(line).into_owned();
            line.clear();
            tx.send(Event::Line(which, s)).is_ok()
        };
        loop {
            let n = match r.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            total += n;
            if let Some(max) = max_total {
                if total > max {
                    let _ = tx.send(Event::Overflow);
                    // Keep draining so the child never blocks on a full pipe
                    // before it is killed.
                    while matches!(r.read(&mut buf), Ok(n) if n > 0) {}
                    let _ = tx.send(Event::Closed);
                    return;
                }
            }
            for &b in &buf[..n] {
                if b == b'\n' || b == b'\r' {
                    if !line.is_empty() && !flush(&mut line, &tx) {
                        return;
                    }
                } else if line.len() < max_line {
                    line.push(b);
                }
            }
        }
        if !line.is_empty() {
            flush(&mut line, &tx);
        }
        let _ = tx.send(Event::Closed);
    })
}

/// Run `cmd` to completion, passing every non-empty output line to `on_line`.
///
/// On cancel, timeout or stdout overflow the process tree is killed and
/// reaped before returning an error.
pub(crate) fn run(
    mut cmd: Command,
    limits: Limits,
    cancel: &Arc<AtomicBool>,
    on_line: &mut dyn FnMut(Stream, &str),
) -> Result<Finished, DlError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(DlError::Cancelled);
    }
    let name = Path::new(cmd.get_program())
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "yt-dlp".into());
    // The onedir launchers are yt-dlp_macos / yt-dlp_linux: errors still say "yt-dlp".
    let name = if name.starts_with("yt-dlp") {
        "yt-dlp".to_string()
    } else {
        name
    };
    // The program's folder must not be deleted while it runs (see store::cleanup).
    let _in_use = InUse::new(Path::new(cmd.get_program()));
    // An updated yt-dlp folder must still hold the files it was installed with.
    check_program_files(Path::new(cmd.get_program()))
        .map_err(|e| DlError::Io(format!("could not start {name}: {e}")))?;
    let mut child =
        spawn(&mut cmd).map_err(|e| DlError::Io(format!("could not start {name}: {e}")))?;
    let (tx, rx) = mpsc::channel();
    let out = child.stdout.take().expect("stdout piped");
    let err = child.stderr.take().expect("stderr piped");
    let h_out = reader(
        out,
        Stream::Stdout,
        Some(limits.max_stdout),
        limits.max_stdout.max(MAX_LINE),
        tx.clone(),
    );
    let h_err = reader(err, Stream::Stderr, None, MAX_LINE, tx);

    let start = Instant::now();
    let mut last_output = Instant::now();
    let mut open = 2;
    let mut stderr_tail = String::new();

    let fail = |child: &mut Child, e: DlError| -> Result<Finished, DlError> {
        kill_tree(child);
        Err(e)
    };
    let timed_out = |t: Duration, tail: &str| {
        DlError::Timeout(format!(
            "{name} timed out while {}: no answer after {} s.",
            limits.step,
            t.as_secs()
        ))
        .with_output(tail)
    };

    while open > 0 {
        if cancel.load(Ordering::SeqCst) {
            return fail(&mut child, DlError::Cancelled);
        }
        if let Some(t) = limits.timeout {
            if start.elapsed() > t {
                return fail(&mut child, timed_out(t, &stderr_tail));
            }
        }
        if let Some(t) = limits.idle_timeout {
            if last_output.elapsed() > t {
                let e = DlError::Timeout(format!(
                    "{name} stopped while {}: no progress for {} s.",
                    limits.step,
                    t.as_secs()
                ))
                .with_output(&stderr_tail);
                return fail(&mut child, e);
            }
        }
        match rx.recv_timeout(POLL) {
            Ok(Event::Line(which, line)) => {
                last_output = Instant::now();
                if which == Stream::Stderr {
                    push_tail(&mut stderr_tail, &line);
                }
                on_line(which, &line);
            }
            Ok(Event::Overflow) => {
                let e = DlError::Ytdlp(format!("{name} printed too much output"))
                    .with_output(&stderr_tail);
                return fail(&mut child, e);
            }
            Ok(Event::Closed) => open -= 1,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    // Both pipes are closed; the process is exiting (or a grandchild kept the
    // pipes open until now). Keep honouring cancel and the timeout.
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {}
            Err(e) => return fail(&mut child, DlError::Io(e.to_string())),
        }
        if cancel.load(Ordering::SeqCst) {
            return fail(&mut child, DlError::Cancelled);
        }
        if let Some(t) = limits.timeout {
            if start.elapsed() > t {
                return fail(&mut child, timed_out(t, &stderr_tail));
            }
        }
        thread::sleep(POLL);
    };
    let _ = h_out.join();
    let _ = h_err.join();
    Ok(Finished {
        status,
        stderr_tail,
        elapsed: start.elapsed(),
    })
}

fn push_tail(tail: &mut String, line: &str) {
    tail.push_str(line);
    tail.push('\n');
    if tail.len() > STDERR_TAIL {
        let mut cut = tail.len() - STDERR_TAIL;
        while !tail.is_char_boundary(cut) {
            cut += 1;
        }
        tail.drain(..cut);
    }
}
