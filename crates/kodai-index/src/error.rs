//! Errors returned by `kodai-index`.

use std::path::PathBuf;

use thiserror::Error;

/// Errors produced by indexing, parsing, watching, and querying `.kodai/index.db`.
#[derive(Debug, Error)]
pub enum IndexError {
    /// Filesystem IO failure.
    #[error(
        "Index IO error during {op} on '{path}'.\n\
         Why: {source}\n\
         Try: verify permissions and free disk space."
    )]
    Io {
        /// Operation label.
        op: &'static str,
        /// Target path.
        path: PathBuf,
        /// Underlying IO error.
        source: std::io::Error,
    },

    /// SQLite database error.
    #[error(
        "Index database error during {op}.\n\
         Why: {source}\n\
         Try: remove `.kodai/index.db` and run `kodai index build` to rebuild."
    )]
    Database {
        /// Operation label.
        op: &'static str,
        /// Underlying SQLite error.
        source: rusqlite::Error,
    },

    /// Tree-sitter parser or query failure.
    #[error(
        "Tree-sitter error for language '{lang}'.\n\
         Why: {message}\n\
         Try: rebuild with the matching `lang-*` feature or update the `.scm` query."
    )]
    Parse {
        /// Language identifier.
        lang: String,
        /// Failure detail.
        message: String,
    },

    /// File watcher error.
    #[error(
        "File watcher error on '{path}'.\n\
         Why: {message}\n\
         Try: increase OS watch limits (e.g. fs.inotify.max_user_watches on Linux) or run manual `kodai index build`."
    )]
    Watch {
        /// Watched path.
        path: PathBuf,
        /// Underlying error message.
        message: String,
    },

    /// Indexing was paused or cancelled.
    #[error("Indexing operation was cancelled.")]
    Cancelled,
}
