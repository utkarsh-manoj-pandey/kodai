//! Actionable error types for `kodai-models`.

use std::path::PathBuf;

use thiserror::Error;

/// Errors returned by model parsing, registry, recommendation, and downloads.
#[derive(Debug, Error)]
pub enum ModelError {
    /// Invalid or corrupt GGUF header/metadata.
    #[error(
        "Invalid or corrupt GGUF model file {path:?}.\n\
         Why: {reason}\n\
         Try: re-pull the model or verify its SHA-256 checksum."
    )]
    CorruptGguf {
        /// Path to GGUF file.
        path: PathBuf,
        /// Cause detail.
        reason: String,
    },

    /// Model not found in SQLite registry or on disk.
    #[error(
        "Model '{id}' was not found.\n\
         Why: no matching model is registered locally.\n\
         Try: run `kodai models list` or `kodai models pull <hf_repo>[:quant]`."
    )]
    NotFound {
        /// Model ID or reference.
        id: String,
    },

    /// Invalid pull specification (`<hf_repo>[:quant]` or URL).
    #[error(
        "Invalid model specification '{spec}'.\n\
         Why: {reason}\n\
         Try: pass `<owner>/<repo>[:quant]` (e.g. `Qwen/Qwen2.5-Coder-3B-Instruct-GGUF:Q4_K_M`) or an `http(s)://` URL."
    )]
    InvalidSpec {
        /// Raw input specification.
        spec: String,
        /// Validation reason.
        reason: String,
    },

    /// User declined download confirmation or non-interactive pull lacked confirmation.
    #[error(
        "Model download cancelled before starting.\n\
         Why: {reason}\n\
         Try: re-run with confirmation (`--yes`) when ready to download."
    )]
    DownloadCancelled {
        /// Cancellation reason.
        reason: String,
    },

    /// Network / HTTP error during pull.
    #[error(
        "Model download failed for '{url}'.\n\
         Why: {reason}\n\
         Try: check network connectivity and re-run `kodai models pull` (partial downloads resume)."
    )]
    Download {
        /// Target URL.
        url: String,
        /// Error reason.
        reason: String,
    },

    /// SHA-256 mismatch on downloaded model.
    #[error(
        "Model SHA-256 verification failed for {path:?}.\n\
         Why: expected '{expected}', got '{actual}'.\n\
         Try: delete the partial file and re-run `kodai models pull`."
    )]
    ChecksumMismatch {
        /// Downloaded file path.
        path: PathBuf,
        /// Expected SHA-256 hex.
        expected: String,
        /// Computed SHA-256 hex.
        actual: String,
    },

    /// Insufficient disk space.
    #[error(
        "Not enough free disk space in {path:?}.\n\
         Why: need at least {needed_bytes} bytes, only {available_bytes} bytes available.\n\
         Try: free space or run `kodai models gc`."
    )]
    InsufficientDisk {
        /// Target path.
        path: PathBuf,
        /// Required bytes.
        needed_bytes: u64,
        /// Available bytes.
        available_bytes: u64,
    },

    /// SQLite database error.
    #[error(
        "Model registry database error during {op}.\n\
         Why: {source}\n\
         Try: verify write permissions in Kodai's data directory."
    )]
    Database {
        /// Operation name.
        op: &'static str,
        /// Underlying rusqlite error.
        #[source]
        source: rusqlite::Error,
    },

    /// Filesystem IO error.
    #[error(
        "Model IO error during {op}.\n\
         Why: {source}\n\
         Try: check disk permissions and free space."
    )]
    Io {
        /// Operation name.
        op: &'static str,
        /// Underlying IO error.
        #[source]
        source: std::io::Error,
    },
}
