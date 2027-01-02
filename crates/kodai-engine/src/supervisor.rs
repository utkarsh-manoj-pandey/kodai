//! Sidecar process supervisor: loopback port allocation, per-launch API key,
//! health polling, bounded log capture, RSS sampling, crash events, and tree shutdown.

use std::collections::VecDeque;
use std::fs::{DirBuilder, OpenOptions};
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kodai_sandbox::{spawn_in_process_tree, ManagedChild};
use reqwest::header::AUTHORIZATION;
use reqwest::redirect::Policy;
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

/// Maximum port-collision retries during sidecar startup.
const MAX_PORT_RETRIES: usize = 3;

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
    /// Optional parent directory for ephemeral API key files (defaults to a fresh private
    /// `0o700` random directory under `std::env::temp_dir()`).
    pub key_dir: Option<PathBuf>,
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
            key_dir: None,
        }
    }
}

#[derive(Debug)]
struct LogTailState {
    buf: VecDeque<u8>,
    total_written: u64,
}

/// Bounded ring buffer storing the tail of sidecar stdout/stderr without unbounded growth.
#[derive(Debug, Clone)]
struct BoundedLogTail {
    state: Arc<Mutex<LogTailState>>,
    max_bytes: usize,
}

impl BoundedLogTail {
    fn new(max_bytes: usize) -> Self {
        Self {
            state: Arc::new(Mutex::new(LogTailState {
                buf: VecDeque::with_capacity(max_bytes.min(4096)),
                total_written: 0,
            })),
            max_bytes,
        }
    }

    fn push_bytes(&self, bytes: &[u8]) {
        let Ok(mut guard) = self.state.lock() else {
            return;
        };
        for &b in bytes {
            if guard.buf.len() >= self.max_bytes {
                guard.buf.pop_front();
            }
            guard.buf.push_back(b);
            guard.total_written = guard.total_written.saturating_add(1);
        }
    }

    fn total_written(&self) -> u64 {
        self.state.lock().map(|g| g.total_written).unwrap_or(0)
    }

    fn snapshot(&self) -> String {
        let Ok(guard) = self.state.lock() else {
            return String::new();
        };
        let bytes: Vec<u8> = guard.buf.iter().copied().collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn snapshot_since(&self, since: u64) -> String {
        let Ok(guard) = self.state.lock() else {
            return String::new();
        };
        let delta = guard.total_written.saturating_sub(since) as usize;
        let take = delta.min(guard.buf.len());
        let skip = guard.buf.len().saturating_sub(take);
        let bytes: Vec<u8> = guard.buf.iter().skip(skip).copied().collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

struct LaunchGuard {
    managed: Option<ManagedChild>,
    api_key_file: Option<PathBuf>,
    api_key_dir: Option<PathBuf>,
}

impl LaunchGuard {
    fn disarm(mut self) -> (Option<ManagedChild>, Option<PathBuf>, Option<PathBuf>) {
        (
            self.managed.take(),
            self.api_key_file.take(),
            self.api_key_dir.take(),
        )
    }
}

impl Drop for LaunchGuard {
    fn drop(&mut self) {
        if let Some(mut managed) = self.managed.take() {
            let _ = managed.force_kill_tree();
        }
        if let Some(kf) = self.api_key_file.take() {
            let _ = std::fs::remove_file(kf);
        }
        if let Some(kd) = self.api_key_dir.take() {
            let _ = std::fs::remove_dir_all(kd);
        }
    }
}

/// Supervised local `llama-server` child process.
pub struct EngineSupervisor {
    child: Arc<Mutex<Option<ManagedChild>>>,
    exited: Arc<AtomicBool>,
    pid: u32,
    port: u16,
    api_key: String,
    api_key_file: Option<PathBuf>,
    api_key_dir: Option<PathBuf>,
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
        let mut last_err = None;
        for attempt in 0..MAX_PORT_RETRIES {
            match Self::start_once(&mut cfg).await {
                Ok(sup) => return Ok(sup),
                Err((err, retry_port)) => {
                    if retry_port && attempt + 1 < MAX_PORT_RETRIES {
                        warn!(
                            attempt = attempt + 1,
                            "engine port collision detected; retrying on a fresh loopback port"
                        );
                        continue;
                    }
                    last_err = Some(err);
                    break;
                }
            }
        }
        Err(last_err.unwrap_or(EngineError::EngineNotFound))
    }

    async fn start_once(cfg: &mut SupervisorConfig) -> Result<Self, (EngineError, bool)> {
        let port = allocate_free_loopback_port().map_err(|e| (e, false))?;
        let api_key = generate_api_key().map_err(|e| (e, false))?;
        cfg.params.host = "127.0.0.1".to_string();
        cfg.params.port = port;
        cfg.params.api_key = api_key.clone();
        let (api_key_file, api_key_dir) =
            write_ephemeral_api_key_file(cfg.key_dir.as_deref(), port, &api_key)
                .map_err(|e| (e, false))?;
        cfg.params.api_key_file = Some(api_key_file.clone());

        let argv = EngineFlags::to_argv(&cfg.params);
        let mut cmd = Command::new(&cfg.binary);
        cmd.args(&argv)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let managed = match spawn_in_process_tree(&mut cmd) {
            Ok(m) => m,
            Err(source) => {
                let _ = std::fs::remove_file(&api_key_file);
                if let Some(kd) = &api_key_dir {
                    let _ = std::fs::remove_dir_all(kd);
                }
                return Err((
                    EngineError::Io {
                        op: "spawn inference engine sidecar",
                        source,
                    },
                    false,
                ));
            }
        };

        let mut guard = LaunchGuard {
            managed: Some(managed),
            api_key_file: Some(api_key_file),
            api_key_dir,
        };
        let pid = guard.managed.as_ref().map(|m| m.child.id()).unwrap_or(0);

        let log_tail = BoundedLogTail::new(MAX_LOG_TAIL_BYTES);
        if let Some(m) = guard.managed.as_mut() {
            if let Some(stdout) = m.child.stdout.take() {
                spawn_pipe_drain(stdout, log_tail.clone(), "stdout", api_key.clone());
            }
            if let Some(stderr) = m.child.stderr.take() {
                spawn_pipe_drain(stderr, log_tail.clone(), "stderr", api_key.clone());
            }
        }

        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let _ = events_tx.send(EngineEvent::Started { port, pid });

        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|err| {
                (
                    EngineError::StartupFailed {
                        backend: cfg.backend.to_string(),
                        reason: format!("failed to build loopback HTTP client: {err}"),
                        hint: "check local TLS/HTTP configuration.".to_string(),
                    },
                    false,
                )
            })?;

        let health_url = format!("http://127.0.0.1:{port}/health");
        let deadline = Instant::now() + cfg.startup_timeout;

        loop {
            let exited_status = guard
                .managed
                .as_mut()
                .and_then(|m| m.child.try_wait().ok().flatten());
            if let Some(status) = exited_status {
                let tail = log_tail.snapshot();
                let is_collision = is_address_in_use(&tail);
                let diags = diagnose_output(&tail, std::env::consts::OS);
                let hint = diags
                    .first()
                    .map(|d| d.fix.clone())
                    .unwrap_or_else(|| "run `kodai doctor --gpu` or inspect logs.".to_string());
                return Err((
                    EngineError::StartupFailed {
                        backend: cfg.backend.to_string(),
                        reason: format!(
                            "engine exited prematurely with status {status}; stderr tail: {}",
                            last_lines(&tail, 6)
                        ),
                        hint,
                    },
                    is_collision,
                ));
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
                if let Some(mut managed) = guard.managed.take() {
                    let _ = managed.terminate_tree(cfg.shutdown_grace);
                }
                return Err((
                    EngineError::StartupFailed {
                        backend: cfg.backend.to_string(),
                        reason: format!(
                            "timed out after {}s waiting for {health_url}; stderr tail: {}",
                            cfg.startup_timeout.as_secs(),
                            last_lines(&tail, 6)
                        ),
                        hint: "verify model path and run `kodai doctor --gpu`.".to_string(),
                    },
                    false,
                ));
            }

            tokio::time::sleep(cfg.health_poll_interval).await;
        }

        let (managed_opt, kf, kd) = guard.disarm();
        let Some(managed) = managed_opt else {
            return Err((
                EngineError::StartupFailed {
                    backend: cfg.backend.to_string(),
                    reason: "internal error: engine handle missing after startup".to_string(),
                    hint: "retry launching the local engine.".to_string(),
                },
                false,
            ));
        };
        let child = Arc::new(Mutex::new(Some(managed)));
        let exited = Arc::new(AtomicBool::new(false));
        let _ = events_tx.send(EngineEvent::Ready);

        // Background health heartbeat + crash/hang/OOM detector.
        let tx_mon = events_tx.clone();
        let tail_mon = log_tail.clone();
        let key_mon = api_key.clone();
        let child_mon = Arc::clone(&child);
        let exited_mon = Arc::clone(&exited);
        let health_client = client;
        let monitor_handle = tokio::spawn(async move {
            let mut consecutive_failures = 0_u32;
            let mut hung_emitted = false;
            let mut last_healthy_offset = tail_mon.total_written();
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                if exited_mon.load(Ordering::SeqCst) {
                    break;
                }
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
                    hung_emitted = false;
                    last_healthy_offset = tail_mon.total_written();
                    continue;
                }
                consecutive_failures += 1;
                let wait_res = child_mon
                    .lock()
                    .ok()
                    .and_then(|mut g| g.as_mut().and_then(|m| m.child.try_wait().ok()));
                match wait_res {
                    Some(Some(status)) => {
                        if !exited_mon.swap(true, Ordering::SeqCst) {
                            // Give pipe-drain threads a brief window to capture final stderr lines.
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            let delta = tail_mon.snapshot_since(last_healthy_offset);
                            let detail = if delta.is_empty() {
                                tail_mon.snapshot()
                            } else {
                                delta
                            };
                            if is_oom_exit(status, &detail) {
                                let _ = tx_mon.send(EngineEvent::Oom { detail });
                            } else {
                                let _ = tx_mon.send(EngineEvent::Crashed {
                                    code: status.code(),
                                    stderr_tail: detail,
                                });
                            }
                        }
                        break;
                    }
                    Some(None) => {
                        if consecutive_failures >= 3 && !hung_emitted {
                            hung_emitted = true;
                            let _ = tx_mon.send(EngineEvent::Hung);
                        }
                    }
                    None => break,
                }
            }
        });

        Ok(Self {
            child,
            exited,
            pid,
            port,
            api_key,
            api_key_file: kf,
            api_key_dir: kd,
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
    /// Emits `EngineEvent::Crashed` at most once across `try_wait` and the health monitor.
    pub fn try_wait(&mut self) -> Option<Option<i32>> {
        if self.exited.load(Ordering::SeqCst) {
            return None;
        }
        let mut guard = self.child.lock().ok()?;
        let managed = guard.as_mut()?;
        match managed.child.try_wait() {
            Ok(Some(status)) => {
                if !self.exited.swap(true, Ordering::SeqCst) {
                    let tail = self.log_tail.snapshot();
                    let _ = self.events_tx.send(EngineEvent::Crashed {
                        code: status.code(),
                        stderr_tail: tail,
                    });
                }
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
        let managed_opt = self.child.lock().ok().and_then(|mut g| g.take());
        if let Some(mut managed) = managed_opt {
            self.exited.store(true, Ordering::SeqCst);
            if let Err(err) = managed.terminate_tree(self.shutdown_grace) {
                warn!("failed to terminate engine process tree: {err}");
            }
            let _ = self.events_tx.send(EngineEvent::Stopped);
        }
        if let Some(kf) = self.api_key_file.take() {
            let _ = std::fs::remove_file(kf);
        }
        if let Some(kd) = self.api_key_dir.take() {
            let _ = std::fs::remove_dir_all(kd);
        }
    }
}

impl Drop for EngineSupervisor {
    fn drop(&mut self) {
        if let Some(handle) = self.monitor_handle.take() {
            handle.abort();
        }
        let managed_opt = self.child.lock().ok().and_then(|mut g| g.take());
        if let Some(mut managed) = managed_opt {
            self.exited.store(true, Ordering::SeqCst);
            let _ = managed.force_kill_tree();
        }
        if let Some(kf) = self.api_key_file.take() {
            let _ = std::fs::remove_file(kf);
        }
        if let Some(kd) = self.api_key_dir.take() {
            let _ = std::fs::remove_dir_all(kd);
        }
    }
}

fn last_lines(tail: &str, count: usize) -> String {
    tail.lines()
        .rev()
        .take(count)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join(" | ")
}

fn is_address_in_use(tail: &str) -> bool {
    let lower = tail.to_ascii_lowercase();
    lower.contains("address already in use")
        || lower.contains("eaddrinuse")
        || lower.contains("os error 98")
        || lower.contains("os error 48")
        || lower.contains("os error 10048")
        || lower.contains("only one usage of each socket address")
}

fn is_oom_exit(status: std::process::ExitStatus, delta_log: &str) -> bool {
    if status.code() == Some(137) {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if status.signal() == Some(9) {
            return true;
        }
    }
    let lower = delta_log.to_ascii_lowercase();
    lower.contains("out of memory")
        || lower.contains("cudamalloc failed")
        || lower.contains("erroroutofdevicememory")
        || lower.contains("vk_error_out_of_device_memory")
        || lower.contains("hiperroroutofmemory")
        || lower.contains("kiogpucommandbuffercallbackerroroutofmemory")
        || lower.contains("insufficient memory")
}

fn write_ephemeral_api_key_file(
    custom_dir: Option<&Path>,
    port: u16,
    api_key: &str,
) -> Result<(PathBuf, Option<PathBuf>), EngineError> {
    let mut nonce = [0_u8; 8];
    getrandom::getrandom(&mut nonce).map_err(|err| EngineError::StartupFailed {
        backend: "local".to_string(),
        reason: format!("OS RNG failure creating ephemeral key dir: {err}"),
        hint: "check system entropy source.".to_string(),
    })?;
    let nonce_hex = hex_lower(&nonce);

    let (dir, owned_dir) = if let Some(base) = custom_dir {
        let mut db = DirBuilder::new();
        db.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            db.mode(0o700);
        }
        db.create(base).map_err(|source| EngineError::Io {
            op: "create configured engine key directory",
            source,
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(base, std::fs::Permissions::from_mode(0o700)).map_err(
                |source| EngineError::Io {
                    op: "chmod 0700 engine key directory",
                    source,
                },
            )?;
        }
        (base.to_path_buf(), None)
    } else {
        let dir =
            std::env::temp_dir().join(format!("kodai-keys-{}-{nonce_hex}", std::process::id()));
        let mut db = DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            db.mode(0o700);
        }
        db.create(&dir).map_err(|source| EngineError::Io {
            op: "create private engine key directory",
            source,
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(
                |source| {
                    let _ = std::fs::remove_dir_all(&dir);
                    EngineError::Io {
                        op: "chmod 0700 private engine key directory",
                        source,
                    }
                },
            )?;
        }
        (dir.clone(), Some(dir))
    };

    let path = dir.join(format!("key-{port}-{nonce_hex}.tmp"));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&path).map_err(|source| {
        if let Some(kd) = &owned_dir {
            let _ = std::fs::remove_dir_all(kd);
        }
        EngineError::Io {
            op: "create ephemeral engine api-key file",
            source,
        }
    })?;
    if let Err(source) = file
        .write_all(api_key.as_bytes())
        .and_then(|()| file.sync_all())
    {
        drop(file);
        let _ = std::fs::remove_file(&path);
        if let Some(kd) = &owned_dir {
            let _ = std::fs::remove_dir_all(kd);
        }
        return Err(EngineError::Io {
            op: "write ephemeral engine api-key file",
            source,
        });
    }
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(
            |source| {
                let _ = std::fs::remove_file(&path);
                if let Some(kd) = &owned_dir {
                    let _ = std::fs::remove_dir_all(kd);
                }
                EngineError::Io {
                    op: "chmod 0600 ephemeral engine api-key file",
                    source,
                }
            },
        )?;
    }
    Ok((path, owned_dir))
}

fn sanitize_and_redact_log_line(line: &str, api_key: &str) -> String {
    let cleaned: String = line
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    let mut out = if !api_key.is_empty() {
        trimmed.replace(api_key, "[REDACTED]")
    } else {
        trimmed.to_string()
    };
    if let Some(idx) = out.to_ascii_lowercase().find("bearer ") {
        let val_start = idx + "bearer ".len();
        let val_end = out[val_start..]
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';'))
            .map(|rel| val_start + rel)
            .unwrap_or(out.len());
        if val_end > val_start {
            out.replace_range(val_start..val_end, "[REDACTED]");
        }
    }
    out
}

fn spawn_pipe_drain<R: std::io::Read + Send + 'static>(
    mut reader: R,
    tail: BoundedLogTail,
    stream_name: &'static str,
    api_key: String,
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
                        let safe = sanitize_and_redact_log_line(line, &api_key);
                        if !safe.is_empty() {
                            debug!(target: "kodai_engine::sidecar", stream = stream_name, "{safe}");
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
        let offset = tail.total_written();
        tail.push_bytes(b"1234");
        assert_eq!(tail.snapshot_since(offset), "1234");
    }

    #[test]
    fn log_sanitization_strips_control_and_redacts_secrets() {
        let line = "auth\x1b[31m failed Bearer topsecret123 key=mysecretkey\r\n";
        let safe = sanitize_and_redact_log_line(line, "mysecretkey");
        assert!(!safe.contains("topsecret123"));
        assert!(!safe.contains("mysecretkey"));
        assert!(!safe.chars().any(char::is_control));
        assert!(safe.contains("[REDACTED]"));
    }
}
