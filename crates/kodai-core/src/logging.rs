//! Bounded, size-capped `tracing` logging with human/JSON formats and redaction stub.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use thiserror::Error;
use tracing_subscriber::fmt::writer::MakeWriter;
use tracing_subscriber::{fmt, EnvFilter};

/// Maximum size of a single log file before rotation (2 MiB).
pub const MAX_LOG_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// Maximum number of rotated backup log files retained.
pub const MAX_ROTATED_FILES: usize = 3;

/// Output format for logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogFormat {
    /// Human-readable terminal/file format.
    #[default]
    Human,
    /// Structured JSON lines.
    Json,
}

/// Configuration for [`init_logging`].
#[derive(Debug, Clone)]
pub struct LogConfig {
    /// Log format.
    pub format: LogFormat,
    /// Optional path to the log file (if `None`, logs only to stderr when enabled).
    pub log_file: Option<PathBuf>,
    /// Maximum bytes per log file before rotation.
    pub max_file_bytes: u64,
    /// Maximum rotated backup files to keep.
    pub max_rotated_files: usize,
    /// Minimum log filter (e.g. `"info"` or `"kodai=debug"`).
    pub filter: String,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            format: LogFormat::Human,
            log_file: None,
            max_file_bytes: MAX_LOG_FILE_BYTES,
            max_rotated_files: MAX_ROTATED_FILES,
            filter: "warn".to_string(),
        }
    }
}

/// Errors returned while initializing logging.
#[derive(Debug, Error)]
pub enum LoggingError {
    /// Failed to create or open the log file.
    #[error(
        "Could not initialize log file at '{path}'.\n\
         Why: {source}\n\
         Try: verify permissions or set KODAI_STATE_DIR to a writable directory."
    )]
    OpenLogFile {
        /// Target log path.
        path: PathBuf,
        /// Underlying IO error.
        source: io::Error,
    },

    /// Failed to set global tracing subscriber.
    #[error(
        "Could not install global tracing subscriber.\n\
         Why: {reason}\n\
         Try: ensure logging is initialized only once per process."
    )]
    Subscriber {
        /// Error detail.
        reason: String,
    },
}

/// Guard returned by [`init_logging`] (flushes on drop).
#[derive(Debug)]
pub struct LoggingGuard {
    writer: Option<RotatingFileWriter>,
}

impl Drop for LoggingGuard {
    fn drop(&mut self) {
        if let Some(w) = &mut self.writer {
            let _ = w.flush();
        }
    }
}

/// Stub secret-redaction helper in the logging pipeline (expanded in M02/M09).
#[must_use]
pub fn redact_secrets(input: &str) -> String {
    // M00 stub: pass-through; M02/M09 replaces matched secret tokens with `[REDACTED]`.
    input.to_string()
}

/// Thread-safe, size-capped rotating file writer.
#[derive(Debug, Clone)]
pub struct RotatingFileWriter {
    inner: Arc<Mutex<RotatingState>>,
}

#[derive(Debug)]
struct RotatingState {
    path: PathBuf,
    file: File,
    current_bytes: u64,
    max_bytes: u64,
    max_files: usize,
}

impl RotatingFileWriter {
    /// Open or create a rotating log file at `path`.
    pub fn new(path: PathBuf, max_bytes: u64, max_files: usize) -> Result<Self, io::Error> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let current_bytes = file.metadata()?.len();
        Ok(Self {
            inner: Arc::new(Mutex::new(RotatingState {
                path,
                file,
                current_bytes,
                max_bytes: max_bytes.max(1024),
                max_files,
            })),
        })
    }

    fn rotate_locked(state: &mut RotatingState) -> io::Result<()> {
        state.file.flush()?;
        if state.max_files > 0 {
            for idx in (1..state.max_files).rev() {
                let src = rotated_path(&state.path, idx);
                let dst = rotated_path(&state.path, idx + 1);
                if src.exists() {
                    let _ = fs::rename(&src, &dst);
                }
            }
            let first = rotated_path(&state.path, 1);
            if state.path.exists() {
                fs::rename(&state.path, &first)?;
            }
        }
        state.file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&state.path)?;
        state.current_bytes = 0;
        Ok(())
    }
}

fn rotated_path(base: &Path, index: usize) -> PathBuf {
    PathBuf::from(format!("{}.{index}", base.display()))
}

impl Write for RotatingFileWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut state = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("log writer mutex poisoned"))?;
        if state.current_bytes + buf.len() as u64 > state.max_bytes {
            Self::rotate_locked(&mut state)?;
        }
        let written = state.file.write(buf)?;
        state.current_bytes += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut state = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("log writer mutex poisoned"))?;
        state.file.flush()
    }
}

impl<'a> MakeWriter<'a> for RotatingFileWriter {
    type Writer = RotatingFileWriter;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Initialize global `tracing` logging according to `config`.
pub fn init_logging(config: &LogConfig) -> Result<LoggingGuard, LoggingError> {
    let env_filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(&config.filter));

    let file_writer = match &config.log_file {
        Some(path) => Some(
            RotatingFileWriter::new(
                path.clone(),
                config.max_file_bytes,
                config.max_rotated_files,
            )
            .map_err(|source| LoggingError::OpenLogFile {
                path: path.clone(),
                source,
            })?,
        ),
        None => None,
    };

    match (config.format, file_writer.clone()) {
        (LogFormat::Human, Some(writer)) => {
            fmt()
                .with_env_filter(env_filter)
                .with_writer(writer)
                .with_ansi(false)
                .try_init()
                .map_err(|e| LoggingError::Subscriber {
                    reason: e.to_string(),
                })?;
        }
        (LogFormat::Json, Some(writer)) => {
            fmt()
                .with_env_filter(env_filter)
                .json()
                .with_writer(writer)
                .try_init()
                .map_err(|e| LoggingError::Subscriber {
                    reason: e.to_string(),
                })?;
        }
        (LogFormat::Human, None) => {
            fmt()
                .with_env_filter(env_filter)
                .with_writer(io::stderr)
                .try_init()
                .map_err(|e| LoggingError::Subscriber {
                    reason: e.to_string(),
                })?;
        }
        (LogFormat::Json, None) => {
            fmt()
                .with_env_filter(env_filter)
                .json()
                .with_writer(io::stderr)
                .try_init()
                .map_err(|e| LoggingError::Subscriber {
                    reason: e.to_string(),
                })?;
        }
    }

    Ok(LoggingGuard {
        writer: file_writer,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn rotating_writer_caps_file_size_and_backups() {
        let tmp = TempDir::new().expect("tempdir");
        let log_path = tmp.path().join("kodai.log");
        let mut writer = RotatingFileWriter::new(log_path.clone(), 1024, 2).expect("writer");

        let chunk = vec![b'a'; 600];
        for _ in 0..8 {
            writer.write_all(&chunk).expect("write");
        }
        writer.flush().expect("flush");

        let main_len = fs::metadata(&log_path).expect("meta").len();
        assert!(main_len <= 1024, "log exceeded cap: {main_len}");
        assert!(rotated_path(&log_path, 1).exists());
        assert!(rotated_path(&log_path, 2).exists());
        assert!(!rotated_path(&log_path, 3).exists());
    }
}
