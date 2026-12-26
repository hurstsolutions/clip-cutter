//! Child processes (ffmpeg, ffprobe, yt-dlp) that die with the app where the OS allows it, so
//! a force-quit or crash does not leave ffmpeg encoding in the background.
//!
//! - Linux: `PR_SET_PDEATHSIG` = SIGKILL, set in the child before `exec`. The signal comes
//!   when the *thread* that spawned the child ends; every caller here waits for its child on
//!   the thread that spawned it, so that is the app's death (or the child's own end).
//! - Windows: every child is put in one job object per app process with
//!   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. Its handle is never closed, so the system closes it
//!   when the app process ends, however it ends, and kills everything in the job. Children
//!   are started with `CREATE_SUSPENDED`, assigned to the job, and only then resumed, so not
//!   even a grandchild can start outside the job. std gives no handle to the child's main
//!   thread, so it is found by listing the threads of the new process (Toolhelp32 snapshot;
//!   a suspended new process has only its initial thread) and resumed with `ResumeThread`.
//!   If that fails the child is killed and the spawn fails, so a child never stays
//!   suspended.
//! - macOS has no equivalent: ffmpeg does not stop on stdin EOF (checked with 7.1: it only
//!   reads keys from stdin) and ignores a broken progress pipe. An orphan runs until its
//!   current pass ends (no further pass is started) and the startup sweep removes the files
//!   it leaves.
use std::io;
use std::process::{Child, Command};

/// Set up `cmd` so its child dies with this process (Linux; elsewhere nothing to set).
pub fn die_with_parent(cmd: &mut Command) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        let parent = libc::pid_t::try_from(std::process::id()).unwrap_or(0);
        // SAFETY: the closure only makes async-signal-safe system calls (prctl, getppid)
        // between fork and exec, and allocates nothing.
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(
                    libc::PR_SET_PDEATHSIG,
                    libc::SIGKILL as libc::c_ulong,
                    0,
                    0,
                    0,
                ) != 0
                {
                    return Err(io::Error::last_os_error());
                }
                // The parent died between fork and prctl: the signal will never come.
                if libc::getppid() != parent {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = cmd;
}

/// Spawn `cmd` (set up with [`die_with_parent`]) and, on Windows, put the child in the app's
/// kill-on-close job object before it runs.
///
/// On Windows this sets the creation flags to `CREATE_NO_WINDOW | CREATE_SUSPENDED`
/// (replacing flags set before; every child of the app wants no console window).
pub fn spawn(cmd: &mut Command) -> io::Result<Child> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(windows_job::CREATE_NO_WINDOW | windows_job::CREATE_SUSPENDED);
        let mut child = cmd.spawn()?;
        windows_job::assign(&child);
        if let Err(e) = windows_job::resume(&child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        Ok(child)
    }
    #[cfg(not(windows))]
    cmd.spawn()
}

#[cfg(windows)]
mod windows_job {
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::sync::OnceLock;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

    pub(super) const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    pub(super) const CREATE_SUSPENDED: u32 =
        windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

    /// The job's handle (as an integer: raw handles are not `Sync`), or 0 if none could be
    /// made. Created once and never closed: it closes when the process ends.
    fn job() -> HANDLE {
        static JOB: OnceLock<usize> = OnceLock::new();
        *JOB.get_or_init(|| {
            // SAFETY: plain Win32 calls with valid arguments; the info struct lives for the
            // call and its size is passed.
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return 0;
                }
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    std::ptr::addr_of!(info).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok == 0 {
                    CloseHandle(job);
                    return 0;
                }
                job as usize
            }
        }) as HANDLE
    }

    pub(super) fn assign(child: &Child) {
        let job = job();
        if job.is_null() {
            return;
        }
        // SAFETY: both handles are valid: the job is never closed and the child is not
        // reaped while `child` is borrowed. Failure (e.g. the process already exited) only
        // means the child is not tied to the app.
        unsafe {
            AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE);
        }
    }

    /// Resume every thread of `child`, which was started suspended (it has only its initial
    /// thread; resuming a thread that is not suspended does nothing). Error if none could be
    /// resumed.
    pub(super) fn resume(child: &Child) -> io::Result<()> {
        let pid = child.id();
        let mut resumed = 0u32;
        // SAFETY: plain Win32 calls; the snapshot and thread handles are closed on every path,
        // the entry struct is initialised with its size as Thread32First requires.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snap == INVALID_HANDLE_VALUE || snap.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut entry = THREADENTRY32 {
                dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
                ..Default::default()
            };
            let mut more = Thread32First(snap, &mut entry) != 0;
            while more {
                if entry.th32OwnerProcessID == pid {
                    let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if !thread.is_null() {
                        if ResumeThread(thread) != u32::MAX {
                            resumed += 1;
                        }
                        CloseHandle(thread);
                    }
                }
                more = Thread32Next(snap, &mut entry) != 0;
            }
            CloseHandle(snap);
        }
        if resumed == 0 {
            return Err(io::Error::other(
                "could not start the program's main thread (it was created suspended)",
            ));
        }
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const HELPER: &str = "CC_CORE_CHILD_HELPER";

    /// Run as a child of the test below: start `sleep` tied to this process, print its pid,
    /// then wait to be killed.
    #[test]
    fn helper_spawns_tied_child() {
        if std::env::var_os(HELPER).is_none() {
            return;
        }
        let mut cmd = Command::new("sleep");
        cmd.arg("60");
        super::die_with_parent(&mut cmd);
        let mut child = super::spawn(&mut cmd).unwrap();
        println!("CHILD {}", child.id());
        // The test kills this process long before `sleep` ends.
        let _ = child.wait();
    }

    fn gone(pid: u32) -> bool {
        // Gone, or a zombie waiting for a reaper (it no longer runs).
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Err(_) => true,
            Ok(s) => s
                .rsplit_once(')')
                .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
        }
    }

    /// QA: ffmpeg kept encoding after the app was killed. A child started through this
    /// module dies when its parent is SIGKILLed.
    #[test]
    fn child_dies_with_killed_parent() {
        let exe = std::env::current_exe().unwrap();
        let mut helper = Command::new(exe)
            .args([
                "--exact",
                "child::tests::helper_spawns_tied_child",
                "--nocapture",
            ])
            .args(["--test-threads", "1"])
            .env(HELPER, "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let out = BufReader::new(helper.stdout.take().unwrap());
        let pid: u32 = out
            .lines()
            .map_while(Result::ok)
            .find_map(|l| {
                // libtest's "test ... " may precede it on the same line.
                l.split_once("CHILD ")
                    .map(|(_, p)| p.trim().parse().unwrap())
            })
            .expect("helper printed the child's pid");
        assert!(!gone(pid), "child running");
        helper.kill().unwrap();
        helper.wait().unwrap();
        let t = Instant::now();
        while !gone(pid) {
            assert!(
                t.elapsed() < Duration::from_secs(5),
                "child {pid} outlived its parent"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
