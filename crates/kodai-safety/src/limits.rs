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
/// Maximum bytes read from the non-Unix stop control port/token file.
#[cfg(not(unix))]
const MAX_STOP_PORT_FILE_BYTES: usize = 256;
/// Timeout applied to stop control IPC operations.
const STOP_IPC_TIMEOUT: Duration = Duration::from_secs(2);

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
            if self.max_wall_clock < Duration::from_secs(1) {
                return Err(BudgetExceeded {
                    dimension: "wall_clock_ms",
                    used: elapsed.as_millis() as u64,
                    limit: self.max_wall_clock.as_millis() as u64,
                });
            }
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
    /// Returns the saturated press count (never wraps past `u8::MAX`).
    pub fn trigger_interrupt(&self) -> u8 {
        let mut prev = self.presses.load(Ordering::SeqCst);
        let count = loop {
            let next = prev.saturating_add(1);
            match self
                .presses
                .compare_exchange(prev, next, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => break next,
                Err(actual) => prev = actual,
            }
        };
        self.token.cancel();
        if count >= 2 {
            self.force_killed.store(true, Ordering::SeqCst);
        }
        count
    }

    /// Whether force-kill was requested (second Ctrl+C or second `kodai stop`).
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
    ///
    /// The listener stays alive after the first `STOP` until the returned
    /// [`StopListenerGuard`] is dropped so a second `kodai stop` escalates to `force_killed`.
    #[cfg(unix)]
    pub fn spawn_stop_listener(&self, state_dir: &Path) -> std::io::Result<StopListenerGuard> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        use tokio::io::AsyncReadExt;
        use tokio::net::UnixListener;

        std::fs::create_dir_all(state_dir)?;
        std::fs::set_permissions(state_dir, std::fs::Permissions::from_mode(0o700))?;
        let sock_path = Self::control_endpoint(state_dir);
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path)?;
        std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))?;
        let meta = std::fs::symlink_metadata(&sock_path)?;
        let owner_id = (meta.dev(), meta.ino());

        let ks = self.clone();
        let shutdown = CancellationToken::new();
        let shutdown_task = shutdown.clone();
        let path_clone = sock_path.clone();
        let handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown_task.cancelled() => break,
                    res = listener.accept() => {
                        if let Ok((mut stream, _)) = res {
                            let mut buf = [0u8; 16];
                            if let Ok(Ok(n)) = tokio::time::timeout(
                                STOP_IPC_TIMEOUT,
                                stream.read(&mut buf),
                            ).await {
                                if buf[..n].trim_ascii() == b"STOP" {
                                    ks.trigger_interrupt();
                                }
                            }
                        }
                    }
                }
            }
            remove_owned_socket(&path_clone, owner_id);
        });

        Ok(StopListenerGuard {
            path: sock_path,
            #[cfg(unix)]
            owner_id,
            shutdown,
            handle,
        })
    }

    /// Start a local stop listener in `state_dir` on non-Unix platforms
    /// (loopback TCP port + random per-launch hex token).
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
        let token = generate_stop_token();
        std::fs::write(&port_path, format!("{addr} {token}\n"))?;
        let _guard = rt.enter();
        let listener = TcpListener::from_std(std_listener)?;

        let ks = self.clone();
        let shutdown = CancellationToken::new();
        let shutdown_task = shutdown.clone();
        let path_clone = port_path.clone();
        let expected_payload = format!("STOP {token}");
        let handle = rt.spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown_task.cancelled() => break,
                    res = listener.accept() => {
                        if let Ok((mut stream, peer)) = res {
                            if !peer.ip().is_loopback() {
                                continue;
                            }
                            let mut buf = [0u8; 128];
                            if let Ok(Ok(n)) = tokio::time::timeout(
                                STOP_IPC_TIMEOUT,
                                stream.read(&mut buf),
                            ).await {
                                if let Ok(msg) = std::str::from_utf8(&buf[..n]) {
                                    if msg.trim() == expected_payload {
                                        ks.trigger_interrupt();
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let _ = std::fs::remove_file(&path_clone);
        });

        Ok(StopListenerGuard {
            path: port_path,
            shutdown,
            handle,
        })
    }

    /// Send a stop signal to a running `kodai` instance in `state_dir`.
    #[cfg(unix)]
    pub async fn send_stop(state_dir: &Path) -> std::io::Result<()> {
        use tokio::io::AsyncWriteExt;
        use tokio::net::UnixStream;

        let sock_path = Self::control_endpoint(state_dir);
        let mut stream = tokio::time::timeout(STOP_IPC_TIMEOUT, UnixStream::connect(&sock_path))
            .await
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::TimedOut, "stop connect timed out")
            })??;
        tokio::time::timeout(STOP_IPC_TIMEOUT, stream.write_all(b"STOP\n"))
            .await
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::TimedOut, "stop write timed out")
            })??;
        Ok(())
    }

    /// Send a stop signal on non-Unix platforms (via localhost port + token file).
    #[cfg(not(unix))]
    pub async fn send_stop(state_dir: &Path) -> std::io::Result<()> {
        use std::io::Read;
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpStream;

        let port_path = Self::control_endpoint(state_dir);
        let file = std::fs::File::open(&port_path)?;
        let mut raw = String::new();
        file.take((MAX_STOP_PORT_FILE_BYTES + 1) as u64)
            .read_to_string(&mut raw)?;
        if raw.len() > MAX_STOP_PORT_FILE_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "stop port file exceeds maximum size",
            ));
        }
        let mut parts = raw.split_whitespace();
        let addr_str = parts.next().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "missing stop listener addr",
            )
        })?;
        let token = parts.next().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "missing stop listener token",
            )
        })?;
        let addr: std::net::SocketAddr = addr_str.parse().map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid stop listener addr",
            )
        })?;
        if !addr.ip().is_loopback() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "refusing non-loopback stop listener address",
            ));
        }
        let mut stream = tokio::time::timeout(STOP_IPC_TIMEOUT, TcpStream::connect(addr))
            .await
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::TimedOut, "stop connect timed out")
            })??;
        let payload = format!("STOP {token}\n");
        tokio::time::timeout(STOP_IPC_TIMEOUT, stream.write_all(payload.as_bytes()))
            .await
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::TimedOut, "stop write timed out")
            })??;
        Ok(())
    }
}

#[cfg(unix)]
fn remove_owned_socket(path: &Path, owner_id: (u64, u64)) {
    use std::os::unix::fs::MetadataExt;
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if (meta.dev(), meta.ino()) == owner_id {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(not(unix))]
fn generate_stop_token() -> String {
    use sha2::{Digest, Sha256};
    use std::collections::hash_map::RandomState;
    use std::hash::BuildHasher;
    use std::sync::atomic::AtomicU64;
    use std::time::{SystemTime, UNIX_EPOCH};

    static TOKEN_SEQ: AtomicU64 = AtomicU64::new(0);
    let mut hasher = Sha256::new();
    // Mix four fresh `RandomState` seeds (backed by OS CSPRNG in `std`) with PID,
    // timestamp nanos, and monotonic counter without adding extra crate dependencies.
    for i in 0u64..4 {
        let val = RandomState::new().hash_one(i);
        hasher.update(val.to_le_bytes());
    }
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(TOKEN_SEQ.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    hasher.update(nanos.to_le_bytes());
    let digest = hasher.finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Guard cleaning up the stop listener socket/file on drop.
#[derive(Debug)]
pub struct StopListenerGuard {
    path: PathBuf,
    #[cfg(unix)]
    owner_id: (u64, u64),
    shutdown: CancellationToken,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for StopListenerGuard {
    fn drop(&mut self) {
        self.shutdown.cancel();
        self.handle.abort();
        #[cfg(unix)]
        remove_owned_socket(&self.path, self.owner_id);
        #[cfg(not(unix))]
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_enforces_limits_and_subsecond_wall_clock() {
        let budget = Budget {
            max_steps: 2,
            ..Default::default()
        };
        let mut usage = BudgetUsage::default();
        assert!(budget.check(&usage).is_ok());
        usage.steps = 2;
        assert!(budget.check(&usage).is_err());

        let sub_sec = Budget {
            max_wall_clock: Duration::from_millis(50),
            ..Default::default()
        };
        let fast_usage = BudgetUsage {
            started_at: Instant::now() - Duration::from_millis(100),
            ..Default::default()
        };
        let err = sub_sec.check(&fast_usage).expect_err("should trip");
        assert_eq!(err.dimension, "wall_clock_ms");
        assert!(err.limit == 50 && err.used >= 100);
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
    fn kill_switch_tracks_graceful_then_force_and_saturates() {
        let ks = KillSwitch::new();
        assert!(!ks.token().is_cancelled());
        assert_eq!(ks.trigger_interrupt(), 1);
        assert!(ks.token().is_cancelled());
        assert!(!ks.is_force_killed());
        assert_eq!(ks.trigger_interrupt(), 2);
        assert!(ks.is_force_killed());

        for _ in 0..300 {
            let count = ks.trigger_interrupt();
            assert!(count >= 2, "press count must saturate, never wrap");
        }
        assert_eq!(ks.trigger_interrupt(), u8::MAX);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_stop_listener_sets_0700_ignores_bad_payload_and_escalates_on_second_stop() {
        use std::os::unix::fs::PermissionsExt;
        use tempfile::TempDir;
        use tokio::io::AsyncWriteExt;
        use tokio::net::UnixStream;

        let dir = TempDir::new().expect("tempdir");
        let state_dir = dir.path().join("state");
        let ks = KillSwitch::new();
        let guard = ks.spawn_stop_listener(&state_dir).expect("spawn listener");

        let mode = std::fs::metadata(&state_dir)
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);

        // Bad payload must be ignored.
        let sock_path = KillSwitch::control_endpoint(&state_dir);
        let mut s = UnixStream::connect(&sock_path).await.expect("connect");
        s.write_all(b"NOPE\n").await.expect("write");
        drop(s);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!ks.token().is_cancelled());

        // First valid stop cancels gracefully without force_kill.
        KillSwitch::send_stop(&state_dir).await.expect("stop 1");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(ks.token().is_cancelled());
        assert!(!ks.is_force_killed());

        // Second valid stop triggers force_killed because listener stayed alive.
        KillSwitch::send_stop(&state_dir).await.expect("stop 2");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(ks.is_force_killed());

        // Replace socket inode before drop -> guard must not unlink unrelated socket.
        let replaced_ino = {
            std::fs::remove_file(&sock_path).expect("rm");
            std::fs::write(&sock_path, b"other").expect("write other");
            use std::os::unix::fs::MetadataExt;
            std::fs::symlink_metadata(&sock_path).expect("m").ino()
        };
        drop(guard);
        assert!(sock_path.exists());
        use std::os::unix::fs::MetadataExt;
        assert_eq!(
            std::fs::symlink_metadata(&sock_path).expect("m2").ino(),
            replaced_ino
        );
    }
}
