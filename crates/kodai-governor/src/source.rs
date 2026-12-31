//! Memory telemetry source trait (`MemorySource`) and `sysinfo` implementation.

use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessesToUpdate, System};

/// Point-in-time memory snapshot consumed by [`crate::Governor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MemSnapshot {
    /// Resident set size of the Kodai agent process in bytes (`0` if unavailable).
    pub rss_agent: u64,
    /// Resident set size of the managed inference engine child process in bytes (`0` if none).
    pub rss_engine: u64,
    /// Total system physical RAM in bytes.
    pub sys_total: u64,
    /// Available system physical RAM in bytes.
    pub sys_available: u64,
    /// True if per-process RSS measurement succeeded on this host.
    pub rss_supported: bool,
    /// True if `engine_pid` was configured and its RSS lookup succeeded this tick.
    #[serde(default)]
    pub engine_rss_ok: bool,
}

impl MemSnapshot {
    /// Combined managed RSS (`rss_agent + rss_engine`).
    #[must_use]
    pub const fn used_managed(self) -> u64 {
        self.rss_agent.saturating_add(self.rss_engine)
    }
}

/// Abstract memory telemetry source (real impl via `sysinfo`; fake impl for tests).
pub trait MemorySource: Send {
    /// Capture a fresh [`MemSnapshot`].
    fn snapshot(&mut self) -> MemSnapshot;
}

/// Cross-platform [`MemorySource`] backed by `sysinfo`.
///
/// If per-process RSS measurement is unavailable on a platform or PID lookup fails,
/// degrades cleanly to system-available-only tracking and sets `rss_supported = false`.
pub struct SysinfoMemorySource {
    sys: System,
    agent_pid: Pid,
    engine_pid: Option<Pid>,
}

impl SysinfoMemorySource {
    /// Create a source monitoring the current process and an optional engine child PID.
    #[must_use]
    pub fn new(engine_pid: Option<u32>) -> Self {
        Self {
            sys: System::new(),
            agent_pid: Pid::from_u32(std::process::id()),
            engine_pid: engine_pid.map(Pid::from_u32),
        }
    }

    /// Update or clear the monitored engine child process PID.
    pub fn set_engine_pid(&mut self, pid: Option<u32>) {
        self.engine_pid = pid.map(Pid::from_u32);
    }
}

impl Default for SysinfoMemorySource {
    fn default() -> Self {
        Self::new(None)
    }
}

impl MemorySource for SysinfoMemorySource {
    fn snapshot(&mut self) -> MemSnapshot {
        self.sys.refresh_memory();
        let sys_total = self.sys.total_memory();
        let sys_available = self.sys.available_memory();

        let mut pids = [self.agent_pid, self.agent_pid];
        let pid_len = if let Some(ep) = self.engine_pid {
            pids[1] = ep;
            2
        } else {
            1
        };
        self.sys
            .refresh_processes(ProcessesToUpdate::Some(&pids[..pid_len]), true);

        let agent_rss = self.sys.process(self.agent_pid).map(|p| p.memory());
        let engine_rss = self
            .engine_pid
            .and_then(|ep| self.sys.process(ep).map(|p| p.memory()));

        MemSnapshot {
            rss_agent: agent_rss.unwrap_or(0),
            rss_engine: engine_rss.unwrap_or(0),
            sys_total,
            sys_available,
            rss_supported: agent_rss.is_some(),
            engine_rss_ok: engine_rss.is_some(),
        }
    }
}
