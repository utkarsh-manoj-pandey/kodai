//! Cross-platform child process-tree management (Unix process groups, Windows Job Objects).

use std::io;
use std::process::{Child, Command};
use std::time::Duration;

/// Handle to a spawned child and its OS process-tree container.
pub struct ManagedChild {
    /// Underlying child process.
    pub child: Child,
    #[cfg(windows)]
    job_handle: windows_sys::Win32::Foundation::HANDLE,
}

impl ManagedChild {
    /// Terminate the entire process tree: graceful signal first, then force-kill after `grace`.
    pub fn terminate_tree(&mut self, grace: Duration) -> io::Result<()> {
        #[cfg(unix)]
        {
            // Check whether child already exited before signaling the process group so we
            // avoid accidentally signaling a recycled PGID.
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return Ok(());
            }
            let pid = self.child.id() as libc::pid_t;
            // SAFETY: `pid` is the positive process-group leader ID created via `process_group(0)`
            // and has not been reaped yet. Sending SIGTERM to `-pid` signals only that group.
            #[allow(unsafe_code)]
            let _ = unsafe { libc::killpg(pid, libc::SIGTERM) };
            let deadline = std::time::Instant::now() + grace;
            while std::time::Instant::now() < deadline {
                // SAFETY: `killpg(pid, 0)` checks whether any process remains in the group.
                #[allow(unsafe_code)]
                let pg_alive = unsafe { libc::killpg(pid, 0) } == 0;
                if !pg_alive {
                    let _ = self.child.try_wait();
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            // SAFETY: `pid` is still the process-group ID; SIGKILL force-terminates any remaining members.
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
            Ok(())
        }

        #[cfg(windows)]
        {
            let _ = grace;
            if self.job_handle != 0 {
                // SAFETY: `job_handle` is a valid Job Object handle owned by `ManagedChild`.
                #[allow(unsafe_code)]
                unsafe {
                    windows_sys::Win32::System::JobObjects::TerminateJobObject(self.job_handle, 1);
                }
            }
            let _ = self.child.wait();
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

#[cfg(windows)]
impl Drop for ManagedChild {
    fn drop(&mut self) {
        if self.job_handle != 0 {
            // SAFETY: `job_handle` was created by `CreateJobObjectW` and is closed once on drop.
            #[allow(unsafe_code)]
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.job_handle);
            }
            self.job_handle = 0;
        }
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
            // SAFETY: `pre_exec` runs between `fork` and `exec` and only invokes the
            // async-signal-safe `prctl(PR_SET_PDEATHSIG, SIGTERM)` syscall so orphaned
            // children receive SIGTERM if Kodai is SIGKILLed.
            #[allow(unsafe_code)]
            unsafe {
                cmd.pre_exec(|| {
                    let _ = libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                    Ok(())
                });
            }
        }
        let child = cmd.spawn()?;
        Ok(ManagedChild { child })
    }

    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };

        // SAFETY: Creating an anonymous Job Object with null security/name pointers.
        #[allow(unsafe_code)]
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job == 0 {
            return Err(io::Error::last_os_error());
        }

        // SAFETY: Zero-initialized `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` is valid for setting flags.
        #[allow(unsafe_code)]
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `job` is a valid handle and `info` is properly sized.
        #[allow(unsafe_code)]
        let ok = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::addr_of!(info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            // SAFETY: Closing valid `job` handle on error path.
            #[allow(unsafe_code)]
            unsafe {
                CloseHandle(job)
            };
            return Err(err);
        }

        let mut child = cmd.spawn()?;
        let proc_handle = child.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
        // SAFETY: Both `job` and `proc_handle` are valid handles.
        #[allow(unsafe_code)]
        let assigned = unsafe { AssignProcessToJobObject(job, proc_handle) };
        if assigned == 0 {
            let err = io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            // SAFETY: Closing valid `job` handle on error path.
            #[allow(unsafe_code)]
            unsafe {
                CloseHandle(job)
            };
            return Err(err);
        }

        Ok(ManagedChild {
            child,
            job_handle: job,
        })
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

        let mut managed = spawn_in_process_group_helper(&mut cmd);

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
    fn spawn_in_process_group_helper(cmd: &mut Command) -> ManagedChild {
        spawn_in_process_tree(cmd).expect("spawn")
    }
}
