//! Sidecar process supervisor: loopback port allocation, per-launch API key,
//! health polling, bounded log capture, RSS sampling, crash events, and tree shutdown.

use std::collections::VecDeque;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kodai_sandbox::{spawn_in_process_tree, ManagedChild};
use reqwest::header::AUTHORIZATION;
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessesToUpdate, System};
use tokio::sync::broadcast;
use tracing::{debug, warn};

use crate::error::EngineError;
use crate::flags::{EngineFlags, EngineParams};
use crate::hardware::diagnose_output;
use crate::installer::hex_lower;
use crate::manifest::BackendKind;

/// Maximum captured stderr/stdout bytes kept in the bounded ring buffer.
const MAX_LOG_TAIL_BYTES: usize = 64 * 1024;

/// Bounded broadcast channel capacity for [`EngineEvent`] notifications.
const EVENT_CHANNEL_CAPACITY: usize = 32;

/// Lifecycle and fault events emitted by [`EngineSupervisor`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EngineEvent {
    /// Sidecar process spawned and listening.
    Started {
        /// Loopback port.
        port: u16,
        /// OS process ID.
        pid: u32,
    },
    /// Health probe passed and engine is ready for requests.
    Ready,
    /// Sidecar exited unexpectedly.
    Crashed {
        /// Exit code if reported.
        code: Option<i32>,
        /// Recent stderr lines.
        stderr_tail: String,
    },
    /// Out-of-memory signature detected in engine logs.
    Oom {
        /// Diagnostic detail.
        detail: String,
    },
    /// Health or generation check timed out.
    Hung,
    /// Clean shutdown completed.
    Stopped,
}

/// Configuration for launching a supervised sidecar engine.
#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    /// Path to `llama-server` executable.
    pub binary: PathBuf,
    /// Active backend label.
    pub backend: BackendKind,
    /// Launch parameters (port/host/api_key will be populated by supervisor).
    pub params: EngineParams,
    /// Maximum time to wait for `/health` to return HTTP 200.
    pub startup_timeout: Duration,
    /// Interval between `/health` probes during startup.
    pub health_poll_interval: Duration,
    /// Graceful shutdown wait before force-killing process tree.
    pub shutdown_grace: Duration,
}

impl SupervisorConfig {
    /// Build a supervisor configuration with safe defaults.
    #[must_use]
    pub fn new(binary: PathBuf, backend: BackendKind, model_path: PathBuf) -> Self {
        Self {
            binary,
            backend,
            params: EngineParams::new(model_path, 0, String::new()),
            startup_timeout: Duration::from_secs(30),
            health_poll_interval: Duration::from_millis(100),
            shutdown_grace: Duration::from_secs(3),
        }
    }
}

/// Bounded ring buffer storing the tail of sidecar stdout/stderr without unbounded growth.
#[derive(Debug, Clone)]
struct BoundedLogTail {
    buf: Arc<Mutex<VecDeque<u8>>>,
    max_bytes: usize,
}

impl BoundedLogTail {
    fn new(max_bytes: usize) -> Self {
        Self {
            buf: Arc::new(Mutex::new(VecDeque::with_capacity(max_bytes.min(4096)))),
            max_bytes,
        }
    }

    fn push_bytes(&self, bytes: &[u8]) {
        let Ok(mut guard) = self.buf.lock() else {
            return;
        };
        for &b in bytes {
            if guard.len() >= self.max_bytes {
                guard.pop_front();
            }
            guard.push_back(b);
        }
    }

    fn snapshot(&self) -> String {
        let Ok(guard) = self.buf.lock() else {
            return String::new();
        };
        let bytes: Vec<u8> = guard.iter().copied().collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// Supervised local `llama-server` child process.
pub struct EngineSupervisor {
    child: Option<ManagedChild>,
    pid: u32,
    port: u16,
    api_key: String,
    api_key_file: Option<PathBuf>,
    backend: BackendKind,
    shutdown_grace: Duration,
    log_tail: BoundedLogTail,
    events_tx: broadcast::Sender<EngineEvent>,
    monitor_handle: Option<tokio::task::JoinHandle<()>>,
    sys: Mutex<System>,
}

impl EngineSupervisor {
    /// Allocate a free loopback port, generate a random per-launch API key,
    /// spawn the sidecar inside an isolated OS process tree, and wait for `/health`.
    pub async fn start(mut cfg: SupervisorConfig) -> Result<Self, EngineError> {
        let port = allocate_free_loopback_port()?;
        let api_key = generate_api_key()?;
        cfg.params.host = "127.0.0.1".to_string();
        cfg.params.port = port;
        cfg.params.api_key = api_key.clone();
        let api_key_file = write_ephemeral_api_key_file(port, &api_key)?;
        cfg.params.api_key_file = Some(api_key_file.clone());

        let argv = EngineFlags::to_argv(&cfg.params);
        let mut cmd = Command::new(&cfg.binary);
        cmd.args(&argv)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut managed = spawn_in_process_tree(&mut cmd).map_err(|source| {
            let _ = std::fs::remove_file(&api_key_file);
            EngineError::Io {
                op: "spawn inference engine sidecar",
                source,
            }
        })?;
        let pid = managed.child.id();

        let log_tail = BoundedLogTail::new(MAX_LOG_TAIL_BYTES);
        if let Some(stdout) = managed.child.stdout.take() {
            spawn_pipe_drain(stdout, log_tail.clone(), "stdout");
        }
        if let Some(stderr) = managed.child.stderr.take() {
            spawn_pipe_drain(stderr, log_tail.clone(), "stderr");
        }

        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let _ = events_tx.send(EngineEvent::Started { port, pid });

        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|err| EngineError::StartupFailed {
                backend: cfg.backend.to_string(),
                reason: format!("failed to build loopback HTTP client: {err}"),
                hint: "check local TLS/HTTP configuration.".to_string(),
            })?;

        let health_url = format!("http://127.0.0.1:{port}/health");
        let deadline = Instant::now() + cfg.startup_timeout;

        loop {
            if let Ok(Some(status)) = managed.child.try_wait() {
                let tail = log_tail.snapshot();
                let diags = diagnose_output(&tail, std::env::consts::OS);
                let hint = diags
                    .first()
                    .map(|d| d.fix.clone())
                    .unwrap_or_else(|| "run `kodai doctor --gpu` or inspect logs.".to_string());
                let _ = managed.force_kill_tree();
                let _ = std::fs::remove_file(&api_key_file);
                return Err(EngineError::StartupFailed {
                    backend: cfg.backend.to_string(),
                    reason: format!(
                        "engine exited prematurely with status {status}; stderr tail: {}",
                        tail.lines()
                            .rev()
                            .take(6)
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect::<Vec<_>>()
                            .join(" | ")
                    ),
                    hint,
                });
            }

            if let Ok(resp) = client
                .get(&health_url)
                .header(AUTHORIZATION, format!("Bearer {api_key}"))
                .send()
                .await
            {
                if resp.status().is_success() {
                    break;
                }
            }

            if Instant::now() >= deadline {
                let tail = log_tail.snapshot();
                let _ = managed.terminate_tree(cfg.shutdown_grace);
                let _ = std::fs::remove_file(&api_key_file);
                return Err(EngineError::StartupFailed {
                    backend: cfg.backend.to_string(),
                    reason: format!(
                        "timed out after {}s waiting for {health_url}; stderr tail: {}",
                        cfg.startup_timeout.as_secs(),
                        tail.lines()
                            .rev()
                            .take(6)
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect::<Vec<_>>()
                            .join(" | ")
                    ),
                    hint: "verify model path and run `kodai doctor --gpu`.".to_string(),
                });
            }

            tokio::time::sleep(cfg.health_poll_interval).await;
        }

        let _ = events_tx.send(EngineEvent::Ready);

        // Background health heartbeat + crash detector.
        let tx_mon = events_tx.clone();
        let tail_mon = log_tail.clone();
        let key_mon = api_key.clone();
        let health_client = client;
        let monitor_handle = tokio::spawn(async move {
            let mut consecutive_failures = 0_u32;
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let ok = match health_client
                    .get(&health_url)
                    .header(AUTHORIZATION, format!("Bearer {key_mon}"))
                    .send()
                    .await
                {
                    Ok(r) => r.status().is_success(),
                    Err(_) => false,
                };
                if ok {
                    consecutive_failures = 0;
                    continue;
                }
                consecutive_failures += 1;
                if consecutive_failures >= 3 {
                    let tail = tail_mon.snapshot();
                    let lower = tail.to_ascii_lowercase();
                    if lower.contains("out of memory") || lower.contains("cudamalloc failed") {
                        let _ = tx_mon.send(EngineEvent::Oom { detail: tail });
                    } else {
                        let _ = tx_mon.send(EngineEvent::Crashed {
                            code: None,
                            stderr_tail: tail,
                        });
                    }
                    break;
                }
            }
        });

        Ok(Self {
            child: Some(managed),
            pid,
            port,
            api_key,
            api_key_file: Some(api_key_file),
            backend: cfg.backend,
            shutdown_grace: cfg.shutdown_grace,
            log_tail,
            events_tx,
            monitor_handle: Some(monitor_handle),
            sys: Mutex::new(System::new()),
        })
    }

    /// Loopback base URL (`http://127.0.0.1:<port>/v1`).
    #[must_use]
    pub fn base_url_v1(&self) -> String {
        format!("http://127.0.0.1:{}/v1", self.port)
    }

    /// Loopback root URL (`http://127.0.0.1:<port>`).
    #[must_use]
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Bound loopback port.
    #[must_use]
    pub const fn port(&self) -> u16 {
        self.port
    }

    /// Per-launch API key (never log this value).
    #[must_use]
    pub fn api_key(&self) -> &str {
        &self.api_key
    }

    /// Child process PID.
    #[must_use]
    pub const fn pid(&self) -> u32 {
        self.pid
    }

    /// Active backend kind.
    #[must_use]
    pub const fn backend(&self) -> BackendKind {
        self.backend
    }

    /// Subscribe to lifecycle/fault [`EngineEvent`]s.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.events_tx.subscribe()
    }

    /// Snapshot recent bounded stdout/stderr output.
    #[must_use]
    pub fn log_tail(&self) -> String {
        self.log_tail.snapshot()
    }

    /// Check whether the sidecar process is still running, returning its exit code if exited.
    pub fn try_wait(&mut self) -> Option<Option<i32>> {
        let managed = self.child.as_mut()?;
        match managed.child.try_wait() {
            Ok(Some(status)) => {
                let tail = self.log_tail.snapshot();
                let _ = self.events_tx.send(EngineEvent::Crashed {
                    code: status.code(),
                    stderr_tail: tail,
                });
                Some(status.code())
            }
            _ => None,
        }
    }

    /// Measure current RSS memory (bytes) of the sidecar child process via cached `sysinfo::System`.
    #[must_use]
    pub fn rss_bytes(&self) -> Option<u64> {
        let mut sys = self.sys.lock().ok()?;
        let pid = Pid::from_u32(self.pid);
        sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
        sys.process(pid).map(|p| p.memory())
    }

    /// Gracefully terminate the sidecar process tree (SIGTERM/Wait, then SIGKILL / TerminateJobObject).
    pub fn shutdown(&mut self) {
        if let Some(handle) = self.monitor_handle.take() {
            handle.abort();
        }
        if let Some(mut managed) = self.child.take() {
            if let Err(err) = managed.terminate_tree(self.shutdown_grace) {
                warn!("failed to terminate engine process tree: {err}");
            }
            let _ = self.events_tx.send(EngineEvent::Stopped);
        }
        if let Some(kf) = self.api_key_file.take() {
            let _ = std::fs::remove_file(kf);
        }
    }
}

impl Drop for EngineSupervisor {
    fn drop(&mut self) {
        if let Some(handle) = self.monitor_handle.take() {
            handle.abort();
        }
        if let Some(mut managed) = self.child.take() {
            let _ = managed.force_kill_tree();
        }
        if let Some(kf) = self.api_key_file.take() {
            let _ = std::fs::remove_file(kf);
        }
    }
}

fn write_ephemeral_api_key_file(port: u16, api_key: &str) -> Result<PathBuf, EngineError> {
    let dir = std::env::temp_dir().join("kodai-engine-keys");
    std::fs::create_dir_all(&dir).map_err(|source| EngineError::Io {
        op: "create engine key directory",
        source,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let path = dir.join(format!("key-{}-{port}.tmp", std::process::id()));
    std::fs::write(&path, api_key.as_bytes()).map_err(|source| EngineError::Io {
        op: "write ephemeral engine api-key file",
        source,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(path)
}

fn spawn_pipe_drain<R: std::io::Read + Send + 'static>(
    mut reader: R,
    tail: BoundedLogTail,
    stream_name: &'static str,
) {
    std::thread::spawn(move || {
        let mut buf = [0_u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    tail.push_bytes(&buf[..n]);
                    let chunk = String::from_utf8_lossy(&buf[..n]);
                    for line in chunk.lines() {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            debug!(target: "kodai_engine::sidecar", stream = stream_name, "{trimmed}");
                        }
                    }
                }
            }
        }
    });
}

/// Bind `127.0.0.1:0` briefly to select an available loopback port.
pub fn allocate_free_loopback_port() -> Result<u16, EngineError> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|source| EngineError::Io {
        op: "bind ephemeral loopback port",
        source,
    })?;
    let port = listener
        .local_addr()
        .map_err(|source| EngineError::Io {
            op: "read ephemeral port",
            source,
        })?
        .port();
    drop(listener);
    Ok(port)
}

/// Generate a 256-bit cryptographically random hex API key for sidecar authentication.
pub fn generate_api_key() -> Result<String, EngineError> {
    let mut bytes = [0_u8; 32];
    getrandom::getrandom(&mut bytes).map_err(|err| EngineError::StartupFailed {
        backend: "local".to_string(),
        reason: format!("OS RNG failure generating sidecar API key: {err}"),
        hint: "check system entropy source.".to_string(),
    })?;
    Ok(hex_lower(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_key_is_random_and_64_hex_chars() {
        let k1 = generate_api_key().expect("k1");
        let k2 = generate_api_key().expect("k2");
        assert_eq!(k1.len(), 64);
        assert_ne!(k1, k2);
        assert!(k1.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn bounded_log_tail_caps_memory() {
        let tail = BoundedLogTail::new(16);
        tail.push_bytes(b"0123456789abcdefghijklmnopqrstuvwxyz");
        let snap = tail.snapshot();
        assert_eq!(snap.len(), 16);
        assert_eq!(snap, "klmnopqrstuvwxyz");
    }
}
