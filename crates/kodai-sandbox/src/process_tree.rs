//! Cross-platform child process-tree management (Unix process groups, Windows Job Objects).

use std::io;
use std::process::{Child, Command};
use std::time::Duration;

#[cfg(windows)]
struct JobHandle(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl JobHandle {
    fn as_raw(&self) -> windows_sys::Win32::Foundation::HANDLE {
        self.0
    }
}

#[cfg(windows)]
impl Drop for JobHandle {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: `self.0` was created by `CreateJobObjectW` and is closed once on drop.
            #[allow(unsafe_code)]
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
            self.0 = 0;
        }
    }
}

/// Handle to a spawned child and its OS process-tree container.
///
/// Note on Linux: `PR_SET_PDEATHSIG` fires when the *forking OS thread* exits,
/// not necessarily the whole process; prefer spawning long-lived children from a
/// dedicated or long-lived thread when using multi-threaded runtimes.
///
/// Note on Windows: `AssignProcessToJobObject` currently runs immediately after
/// `Command::spawn()`. Race-free `CREATE_SUSPENDED` + `ResumeThread` assignment
/// is scheduled for the M06 full sandbox milestone.
pub struct ManagedChild {
    /// Underlying child process.
    pub child: Child,
    #[cfg(unix)]
    reaped: bool,
    #[cfg(windows)]
    job_handle: JobHandle,
}

impl ManagedChild {
    /// Terminate the entire process tree: graceful signal first, then force-kill after `grace`.
    pub fn terminate_tree(&mut self, grace: Duration) -> io::Result<()> {
        #[cfg(unix)]
        {
            if self.reaped {
                return Ok(());
            }
            let pid = libc::pid_t::try_from(self.child.id()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "child pid overflows pid_t")
            })?;
            if pid <= 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid non-positive child pid",
                ));
            }

            // Signal the process group BEFORE calling `try_wait()` so surviving
            // grandchildren still receive SIGTERM even if the group leader already
            // exited (and remains a zombie holding the PGID until reaped).
            // SAFETY: `pid` is a positive process-group leader ID created via
            // `process_group(0)` and has not been reaped by `ManagedChild`.
            // POSIX `killpg(pid, sig)` signals process group `pid` (equivalent to `kill(-pid, sig)`).
            #[allow(unsafe_code)]
            let term_rc = unsafe { libc::killpg(pid, libc::SIGTERM) };
            if term_rc != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                let _ = self.child.try_wait();
                self.reaped = true;
                return Ok(());
            }

            let deadline = std::time::Instant::now() + grace;
            while std::time::Instant::now() < deadline {
                // SAFETY: `killpg(pid, 0)` probes whether any process remains in the group.
                #[allow(unsafe_code)]
                let pg_alive = unsafe { libc::killpg(pid, 0) } == 0;
                if !pg_alive {
                    let _ = self.child.try_wait();
                    self.reaped = true;
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(15));
            }

            // SAFETY: `pid` is still the un-reaped process-group ID; SIGKILL force-terminates
            // any remaining members in that group.
            #[allow(unsafe_code)]
            let _ = unsafe { libc::killpg(pid, libc::SIGKILL) };
            let _ = self.child.wait();
            // Wait briefly for kernel to clean up killed group members.
            for _ in 0..20 {
                // SAFETY: `killpg(pid, 0)` checks whether any process remains in the group.
                #[allow(unsafe_code)]
                if unsafe { libc::killpg(pid, 0) } != 0 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            self.reaped = true;
            Ok(())
        }

        #[cfg(windows)]
        {
            let _ = grace;
            let mut term_err: Option<io::Error> = None;
            if self.job_handle.as_raw() != 0 {
                // SAFETY: `job_handle` is a valid Job Object handle owned by `ManagedChild`.
                #[allow(unsafe_code)]
                let ok = unsafe {
                    windows_sys::Win32::System::JobObjects::TerminateJobObject(
                        self.job_handle.as_raw(),
                        1,
                    )
                };
                if ok == 0 {
                    term_err = Some(io::Error::last_os_error());
                }
            }
            let _ = self.child.wait();
            if let Some(err) = term_err {
                return Err(err);
            }
            Ok(())
        }

        #[cfg(not(any(unix, windows)))]
        {
            let _ = grace;
            let _ = self.child.kill();
            let _ = self.child.wait();
            Ok(())
        }
    }

    /// Force-kill the entire process tree immediately.
    pub fn force_kill_tree(&mut self) -> io::Result<()> {
        self.terminate_tree(Duration::from_millis(0))
    }
}

/// Spawn `cmd` in an isolated process group (Unix) or Job Object (Windows)
/// so the entire descendant tree can be terminated together.
pub fn spawn_in_process_tree(cmd: &mut Command) -> io::Result<ManagedChild> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
        #[cfg(target_os = "linux")]
        {
            // Capture parent PID before fork so we can detect if the parent died
            // in the window between `fork()` and `prctl(PR_SET_PDEATHSIG, ...)`.
            // SAFETY: `getpid()` is always safe and side-effect-free.
            #[allow(unsafe_code)]
            let parent_pid = unsafe { libc::getpid() };
            // SAFETY: `pre_exec` runs between `fork` and `exec` and only invokes
            // async-signal-safe syscalls (`prctl`, `getppid`, `_exit`) so orphaned
            // children receive SIGTERM if the spawning parent dies.
            // Note: on Linux, `PDEATHSIG` triggers when the forking thread exits.
            #[allow(unsafe_code)]
            unsafe {
                cmd.pre_exec(move || {
                    let _ = libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                    if libc::getppid() != parent_pid {
                        libc::_exit(127);
                    }
                    Ok(())
                });
            }
        }
        let child = cmd.spawn()?;
        Ok(ManagedChild {
            child,
            reaped: false,
        })
    }

    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };

        // SAFETY: Creating an anonymous Job Object with null security/name pointers.
        #[allow(unsafe_code)]
        let raw_job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw_job == 0 {
            return Err(io::Error::last_os_error());
        }
        // Wrap immediately in RAII guard so any subsequent error (including `cmd.spawn()`)
        // closes the handle without leaking.
        let job_handle = JobHandle(raw_job);

        // SAFETY: Zero-initialized `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` is valid for setting flags.
        #[allow(unsafe_code)]
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `job_handle` is a valid handle and `info` is properly sized.
        #[allow(unsafe_code)]
        let ok = unsafe {
            SetInformationJobObject(
                job_handle.as_raw(),
                JobObjectExtendedLimitInformation,
                std::ptr::addr_of!(info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }

        let mut child = cmd.spawn()?;
        let proc_handle = child.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
        // SAFETY: Both `job_handle` and `proc_handle` are valid handles.
        // Note: race-free `CREATE_SUSPENDED` + `ResumeThread` is tracked for M06.
        #[allow(unsafe_code)]
        let assigned = unsafe { AssignProcessToJobObject(job_handle.as_raw(), proc_handle) };
        if assigned == 0 {
            let err = io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }

        Ok(ManagedChild { child, job_handle })
    }

    #[cfg(not(any(unix, windows)))]
    {
        let child = cmd.spawn()?;
        Ok(ManagedChild { child })
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::*;

    #[cfg(windows)]
    #[test]
    fn terminates_process_tree_on_windows() {
        use super::*;
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", "ping -n 30 127.0.0.1 >nul"]);
        let mut managed = spawn_in_process_tree(&mut cmd).expect("spawn cmd under job");
        std::thread::sleep(Duration::from_millis(100));
        managed
            .terminate_tree(Duration::from_millis(200))
            .expect("terminate job tree");
    }

    #[cfg(unix)]
    #[test]
    fn terminates_entire_process_tree_on_unix() {
        use std::fs;
        use tempfile::TempDir;

        let dir = TempDir::new().expect("tempdir");
        let pid_file = dir.path().join("grandchild.pid");

        // Spawn sh -> subshell -> background sleep grandchild, recording grandchild PID.
        let script = format!("sleep 30 & echo $! > '{}' ; wait", pid_file.display());
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(&script);

        let mut managed = spawn_in_process_tree(&mut cmd).expect("spawn");

        // Wait briefly for grandchild PID file to appear.
        let mut gc_pid: Option<i32> = None;
        for _ in 0..40 {
            if let Ok(raw) = fs::read_to_string(&pid_file) {
                if let Ok(p) = raw.trim().parse::<i32>() {
                    gc_pid = Some(p);
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let gc_pid = gc_pid.expect("grandchild pid should be written");

        managed
            .terminate_tree(Duration::from_millis(100))
            .expect("terminate tree");

        // Calling terminate_tree a second time must be a safe no-op.
        managed
            .terminate_tree(Duration::from_millis(10))
            .expect("second terminate");

        // Verify grandchild is no longer alive (ESRCH, or zombie awaiting PID-1 reap in container).
        std::thread::sleep(Duration::from_millis(50));
        // SAFETY: `kill(pid, 0)` probes existence without sending a signal.
        #[allow(unsafe_code)]
        let alive = unsafe { libc::kill(gc_pid, 0) };
        if alive == 0 {
            let stat = fs::read_to_string(format!("/proc/{gc_pid}/stat")).unwrap_or_default();
            let is_zombie = stat.contains(") Z ");
            assert!(
                is_zombie,
                "grandchild process {gc_pid} should be dead or zombie, stat={stat}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn signals_surviving_grandchild_even_after_leader_exits() {
        use std::fs;
        use tempfile::TempDir;

        let dir = TempDir::new().expect("tempdir");
        let pid_file = dir.path().join("orphan.pid");
        // Leader exits immediately while grandchild stays alive in the same process group.
        let script = format!("sleep 30 & echo $! > '{}' ; exit 0", pid_file.display());
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(&script);

        let mut managed = spawn_in_process_tree(&mut cmd).expect("spawn");
        let mut gc_pid: Option<i32> = None;
        for _ in 0..40 {
            if let Ok(raw) = fs::read_to_string(&pid_file) {
                if let Ok(p) = raw.trim().parse::<i32>() {
                    gc_pid = Some(p);
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let gc_pid = gc_pid.expect("grandchild pid written");
        // Give leader time to exit into zombie state (un-reaped by us).
        std::thread::sleep(Duration::from_millis(100));

        managed
            .terminate_tree(Duration::from_millis(100))
            .expect("terminate tree");

        std::thread::sleep(Duration::from_millis(50));
        // SAFETY: `kill(pid, 0)` probes existence without sending a signal.
        #[allow(unsafe_code)]
        let alive = unsafe { libc::kill(gc_pid, 0) };
        if alive == 0 {
            let stat = fs::read_to_string(format!("/proc/{gc_pid}/stat")).unwrap_or_default();
            assert!(
                stat.contains(") Z "),
                "surviving grandchild {gc_pid} should be terminated, stat={stat}"
            );
        }
    }
}
