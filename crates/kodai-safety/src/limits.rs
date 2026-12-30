//! Resource budgets, loop/oscillation detection, and kill-switch control.

use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use thiserror::Error;
use tokio_util::sync::CancellationToken;

/// Maximum entries retained in [`LoopDetector`] history.
pub const MAX_LOOP_WINDOW: usize = 32;

/// Hard resource budget enforced at the tool-call gate.
#[derive(Debug, Clone)]
pub struct Budget {
    /// Maximum agent loop steps.
    pub max_steps: u32,
    /// Maximum cumulative tokens (input + output).
    pub max_tokens: u64,
    /// Maximum wall-clock duration.
    pub max_wall_clock: Duration,
    /// Maximum distinct files modified.
    pub max_files_changed: u32,
    /// Maximum shell commands run.
    pub max_commands_run: u32,
    /// Maximum cumulative bytes written.
    pub max_bytes_written: u64,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            max_steps: 40,
            max_tokens: 250_000,
            max_wall_clock: Duration::from_secs(900),
            max_files_changed: 30,
            max_commands_run: 50,
            max_bytes_written: 4 * 1024 * 1024,
        }
    }
}

/// Live usage counters checked against [`Budget`].
#[derive(Debug, Clone)]
pub struct BudgetUsage {
    /// Start instant.
    pub started_at: Instant,
    /// Steps executed.
    pub steps: u32,
    /// Tokens consumed.
    pub tokens: u64,
    /// Files modified.
    pub files_changed: u32,
    /// Commands executed.
    pub commands_run: u32,
    /// Bytes written.
    pub bytes_written: u64,
}

impl Default for BudgetUsage {
    fn default() -> Self {
        Self {
            started_at: Instant::now(),
            steps: 0,
            tokens: 0,
            files_changed: 0,
            commands_run: 0,
            bytes_written: 0,
        }
    }
}

/// Budget exceeded error (maps to CLI exit code `4`).
#[derive(Debug, Error)]
#[error(
    "Run budget exhausted ({dimension}: used {used} / limit {limit}).\n\
     Why: safety limit prevents runaway token/file/time usage.\n\
     Try: narrow the task or raise the limit in `kodai.toml` / CLI flags."
)]
pub struct BudgetExceeded {
    /// Budget dimension that tripped.
    pub dimension: &'static str,
    /// Observed usage.
    pub used: u64,
    /// Configured limit.
    pub limit: u64,
}

impl Budget {
    /// Verify `usage` is within all configured limits.
    pub fn check(&self, usage: &BudgetUsage) -> Result<(), BudgetExceeded> {
        if usage.steps >= self.max_steps {
            return Err(BudgetExceeded {
                dimension: "steps",
                used: u64::from(usage.steps),
                limit: u64::from(self.max_steps),
            });
        }
        if usage.tokens >= self.max_tokens {
            return Err(BudgetExceeded {
                dimension: "tokens",
                used: usage.tokens,
                limit: self.max_tokens,
            });
        }
        let elapsed = usage.started_at.elapsed();
        if elapsed >= self.max_wall_clock {
            return Err(BudgetExceeded {
                dimension: "wall_clock_secs",
                used: elapsed.as_secs(),
                limit: self.max_wall_clock.as_secs(),
            });
        }
        if usage.files_changed >= self.max_files_changed {
            return Err(BudgetExceeded {
                dimension: "files_changed",
                used: u64::from(usage.files_changed),
                limit: u64::from(self.max_files_changed),
            });
        }
        if usage.commands_run >= self.max_commands_run {
            return Err(BudgetExceeded {
                dimension: "commands_run",
                used: u64::from(usage.commands_run),
                limit: u64::from(self.max_commands_run),
            });
        }
        if usage.bytes_written >= self.max_bytes_written {
            return Err(BudgetExceeded {
                dimension: "bytes_written",
                used: usage.bytes_written,
                limit: self.max_bytes_written,
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ActionDigest {
    tool: String,
    args_hash: u64,
    result_hash: u64,
    target_file: Option<String>,
    content_hash: Option<u64>,
}

/// Detects repeated identical tool calls and A -> B -> A edit oscillation.
#[derive(Debug, Clone)]
pub struct LoopDetector {
    history: VecDeque<ActionDigest>,
    repeat_threshold: usize,
}

impl Default for LoopDetector {
    fn default() -> Self {
        Self::new(3)
    }
}

impl LoopDetector {
    /// Create a detector that trips after `repeat_threshold` identical actions.
    #[must_use]
    pub fn new(repeat_threshold: usize) -> Self {
        Self {
            history: VecDeque::with_capacity(MAX_LOOP_WINDOW),
            repeat_threshold: repeat_threshold.max(2),
        }
    }

    /// Record a completed tool call and return `Some(reason)` if a loop or
    /// oscillation is detected.
    pub fn record(
        &mut self,
        tool: &str,
        normalized_args: &str,
        result_digest: &str,
        target_file: Option<&str>,
        after_content_hash: Option<u64>,
    ) -> Option<String> {
        let entry = ActionDigest {
            tool: tool.to_string(),
            args_hash: hash_str(normalized_args),
            result_hash: hash_str(result_digest),
            target_file: target_file.map(str::to_string),
            content_hash: after_content_hash,
        };

        if self.history.len() == MAX_LOOP_WINDOW {
            self.history.pop_front();
        }
        self.history.push_back(entry.clone());

        let repeats = self
            .history
            .iter()
            .filter(|e| {
                e.tool == entry.tool
                    && e.args_hash == entry.args_hash
                    && e.result_hash == entry.result_hash
            })
            .count();
        if repeats >= self.repeat_threshold {
            return Some(format!(
                "loop detected: tool '{}' repeated {} times with identical args and result",
                entry.tool, repeats
            ));
        }

        // Detect A -> B -> A oscillation on the same target file.
        if let (Some(file), Some(curr_hash)) = (&entry.target_file, entry.content_hash) {
            let file_hashes: Vec<u64> = self
                .history
                .iter()
                .filter(|e| e.target_file.as_deref() == Some(file.as_str()))
                .filter_map(|e| e.content_hash)
                .collect();
            if file_hashes.len() >= 3 {
                let n = file_hashes.len();
                if file_hashes[n - 1] == curr_hash
                    && file_hashes[n - 3] == curr_hash
                    && file_hashes[n - 2] != curr_hash
                {
                    return Some(format!(
                        "edit oscillation detected on '{file}' (A -> B -> A)"
                    ));
                }
            }
        }

        None
    }
}

fn hash_str(s: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut hasher);
    hasher.finish()
}

/// Double-press kill switch + remote `kodai stop` trigger.
#[derive(Debug, Clone)]
pub struct KillSwitch {
    token: CancellationToken,
    presses: Arc<AtomicU8>,
    force_killed: Arc<AtomicBool>,
}

impl Default for KillSwitch {
    fn default() -> Self {
        Self::new()
    }
}

impl KillSwitch {
    /// Create a new [`KillSwitch`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            token: CancellationToken::new(),
            presses: Arc::new(AtomicU8::new(0)),
            force_killed: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Borrow the underlying [`CancellationToken`].
    #[must_use]
    pub fn token(&self) -> CancellationToken {
        self.token.clone()
    }

    /// Handle an interrupt signal (1st = graceful cancel, 2nd = force-kill).
    /// Returns the new press count.
    pub fn trigger_interrupt(&self) -> u8 {
        let prev = self.presses.fetch_add(1, Ordering::SeqCst);
        let count = prev.saturating_add(1);
        self.token.cancel();
        if count >= 2 {
            self.force_killed.store(true, Ordering::SeqCst);
        }
        count
    }

    /// Whether force-kill was requested (second Ctrl+C).
    #[must_use]
    pub fn is_force_killed(&self) -> bool {
        self.force_killed.load(Ordering::SeqCst)
    }

    /// Path to the user-restricted stop control endpoint inside `state_dir`.
    #[must_use]
    pub fn control_endpoint(state_dir: &Path) -> PathBuf {
        #[cfg(unix)]
        {
            state_dir.join("kodai.stop.sock")
        }
        #[cfg(not(unix))]
        {
            state_dir.join("kodai.stop.port")
        }
    }

    /// Start a local stop listener in `state_dir` so `kodai stop` can cancel this run.
    #[cfg(unix)]
    pub fn spawn_stop_listener(&self, state_dir: &Path) -> std::io::Result<StopListenerGuard> {
        use std::os::unix::fs::PermissionsExt;
        use tokio::io::AsyncReadExt;
        use tokio::net::UnixListener;

        std::fs::create_dir_all(state_dir)?;
        let sock_path = Self::control_endpoint(state_dir);
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path)?;
        std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))?;

        let ks = self.clone();
        let path_clone = sock_path.clone();
        let handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = ks.token.cancelled() => break,
                    res = listener.accept() => {
                        if let Ok((mut stream, _)) = res {
                            let mut buf = [0u8; 16];
                            let _ = stream.read(&mut buf).await;
                            ks.trigger_interrupt();
                            break;
                        }
                    }
                }
            }
            let _ = std::fs::remove_file(&path_clone);
        });

        Ok(StopListenerGuard {
            path: sock_path,
            handle,
        })
    }

    /// Start a local stop listener in `state_dir` on non-Unix platforms (localhost TCP port file).
    #[cfg(not(unix))]
    pub fn spawn_stop_listener(&self, state_dir: &Path) -> std::io::Result<StopListenerGuard> {
        use tokio::io::AsyncReadExt;
        use tokio::net::TcpListener;

        std::fs::create_dir_all(state_dir)?;
        let port_path = Self::control_endpoint(state_dir);
        let rt = tokio::runtime::Handle::try_current()
            .map_err(|_| std::io::Error::other("no active tokio runtime for stop listener"))?;
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        std_listener.set_nonblocking(true)?;
        let addr = std_listener.local_addr()?;
        std::fs::write(&port_path, addr.to_string())?;
        let _guard = rt.enter();
        let listener = TcpListener::from_std(std_listener)?;

        let ks = self.clone();
        let path_clone = port_path.clone();
        let handle = rt.spawn(async move {
            loop {
                tokio::select! {
                    _ = ks.token.cancelled() => break,
                    res = listener.accept() => {
                        if let Ok((mut stream, _)) = res {
                            let mut buf = [0u8; 16];
                            let _ = stream.read(&mut buf).await;
                            ks.trigger_interrupt();
                            break;
                        }
                    }
                }
            }
            let _ = std::fs::remove_file(&path_clone);
        });

        Ok(StopListenerGuard {
            path: port_path,
            handle,
        })
    }

    /// Send a stop signal to a running `kodai` instance in `state_dir`.
    #[cfg(unix)]
    pub async fn send_stop(state_dir: &Path) -> std::io::Result<()> {
        use tokio::io::AsyncWriteExt;
        use tokio::net::UnixStream;

        let sock_path = Self::control_endpoint(state_dir);
        let mut stream = UnixStream::connect(&sock_path).await?;
        stream.write_all(b"STOP\n").await?;
        Ok(())
    }

    /// Send a stop signal on non-Unix platforms (via localhost port file).
    #[cfg(not(unix))]
    pub async fn send_stop(state_dir: &Path) -> std::io::Result<()> {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpStream;

        let port_path = Self::control_endpoint(state_dir);
        let raw = std::fs::read_to_string(&port_path)?;
        let addr = raw.trim();
        let mut stream = TcpStream::connect(addr).await?;
        stream.write_all(b"STOP\n").await?;
        Ok(())
    }
}

/// Guard cleaning up the stop listener socket/file on drop.
#[derive(Debug)]
pub struct StopListenerGuard {
    path: PathBuf,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for StopListenerGuard {
    fn drop(&mut self) {
        self.handle.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_enforces_limits() {
        let budget = Budget {
            max_steps: 2,
            ..Default::default()
        };
        let mut usage = BudgetUsage::default();
        assert!(budget.check(&usage).is_ok());
        usage.steps = 2;
        assert!(budget.check(&usage).is_err());
    }

    #[test]
    fn loop_detector_catches_repeats_and_oscillation() {
        let mut det = LoopDetector::new(3);
        assert!(det.record("read_file", "a.rs", "ok", None, None).is_none());
        assert!(det.record("read_file", "a.rs", "ok", None, None).is_none());
        assert!(det.record("read_file", "a.rs", "ok", None, None).is_some());

        let mut osc = LoopDetector::new(5);
        assert!(osc
            .record("edit", "1", "ok", Some("f.rs"), Some(100))
            .is_none());
        assert!(osc
            .record("edit", "2", "ok", Some("f.rs"), Some(200))
            .is_none());
        let msg = osc.record("edit", "3", "ok", Some("f.rs"), Some(100));
        assert!(msg.is_some());
    }

    #[test]
    fn kill_switch_tracks_graceful_then_force() {
        let ks = KillSwitch::new();
        assert!(!ks.token().is_cancelled());
        assert_eq!(ks.trigger_interrupt(), 1);
        assert!(ks.token().is_cancelled());
        assert!(!ks.is_force_killed());
        assert_eq!(ks.trigger_interrupt(), 2);
        assert!(ks.is_force_killed());
    }
}
