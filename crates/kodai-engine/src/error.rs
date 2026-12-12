//! Actionable error types for `kodai-engine`.

use std::path::PathBuf;

use thiserror::Error;

/// Errors returned by engine management, installation, hardware detection, and supervision.
#[derive(Debug, Error)]
pub enum EngineError {
    /// Requested backend is unsupported in this build or on this OS.
    #[error(
        "Engine backend '{backend}' is not available.\n\
         Why: {reason}\n\
         Try: {hint}"
    )]
    UnsupportedBackend {
        /// Backend name.
        backend: String,
        /// Why it is unavailable.
        reason: String,
        /// Actionable suggestion.
        hint: String,
    },

    /// No asset found in the manifest for the current OS/arch/backend.
    #[error(
        "No prebuilt engine asset found for {os}/{arch} ({backend}).\n\
         Why: the embedded engine manifest has no matching entry.\n\
         Try: install a system `llama-server` on PATH, or provide a custom manifest via `KODAI_ENGINE_MANIFEST`."
    )]
    ManifestMissing {
        /// Target OS.
        os: String,
        /// Target architecture.
        arch: String,
        /// Requested backend.
        backend: String,
    },

    /// Embedded or user manifest failed to parse.
    #[error(
        "Could not parse engine manifest.\n\
         Why: {reason}\n\
         Try: check JSON syntax or unset `KODAI_ENGINE_MANIFEST` to use the built-in manifest."
    )]
    ManifestInvalid {
        /// Parse/validation failure detail.
        reason: String,
    },

    /// Asset checksum missing/unpinned or mismatched.
    #[error(
        "Engine asset checksum verification failed.\n\
         Why: expected '{expected}', got '{actual}'.\n\
         Try: re-run `kodai engine install {backend}` or verify the manifest SHA-256."
    )]
    ChecksumMismatch {
        /// Backend being installed.
        backend: String,
        /// Expected SHA-256 hex digest.
        expected: String,
        /// Computed SHA-256 hex digest.
        actual: String,
    },

    /// Archive contains an unsafe path traversal or symlink entry.
    #[error(
        "Refused to unpack engine archive {archive:?}.\n\
         Why: unsafe archive entry '{entry}' ({reason}).\n\
         Try: download only from a verified release manifest."
    )]
    UnsafeArchiveEntry {
        /// Archive path.
        archive: PathBuf,
        /// Offending entry path.
        entry: String,
        /// Security reason (e.g. path traversal, symlink).
        reason: String,
    },

    /// Download or HTTP error.
    #[error(
        "Engine download failed for '{url}'.\n\
         Why: {reason}\n\
         Try: check network connectivity and re-run `kodai engine install` (partial downloads resume automatically)."
    )]
    Download {
        /// Download URL.
        url: String,
        /// Error reason.
        reason: String,
    },

    /// Insufficient disk space for download/unpack.
    #[error(
        "Not enough free disk space in {path:?}.\n\
         Why: need at least {needed_bytes} bytes, only {available_bytes} bytes available.\n\
         Try: free disk space or run `kodai models gc`."
    )]
    InsufficientDisk {
        /// Target directory.
        path: PathBuf,
        /// Required bytes.
        needed_bytes: u64,
        /// Available bytes.
        available_bytes: u64,
    },

    /// No engine binary is installed or found on PATH.
    #[error(
        "No local inference engine binary is available.\n\
         Why: no managed engine is installed and `llama-server` was not found on PATH.\n\
         Try: run `kodai engine install cpu` (or `vulkan` / `metal`), or install `llama-server`."
    )]
    EngineNotFound,

    /// Sidecar failed to start or become healthy.
    #[error(
        "Could not start the local inference engine ({backend}).\n\
         Why: {reason}\n\
         Try: {hint}"
    )]
    StartupFailed {
        /// Active backend label.
        backend: String,
        /// Detailed reason or stderr tail.
        reason: String,
        /// Actionable hint (often from GPU doctor).
        hint: String,
    },

    /// Flag drift detected between `EngineFlags` and `<engine> --help`.
    #[error(
        "Engine binary {binary:?} is missing expected CLI flags: {missing:?}.\n\
         Why: the installed llama.cpp version may differ from the pinned Kodai version.\n\
         Try: run `kodai engine install` to install the pinned engine build."
    )]
    FlagDrift {
        /// Engine binary path.
        binary: PathBuf,
        /// Missing flag names.
        missing: Vec<String>,
    },

    /// Generic filesystem / IO error.
    #[error(
        "Engine IO error during {op}.\n\
         Why: {source}\n\
         Try: check permissions under the Kodai data directory."
    )]
    Io {
        /// Operation description.
        op: &'static str,
        /// Underlying IO error.
        #[source]
        source: std::io::Error,
    },
}
