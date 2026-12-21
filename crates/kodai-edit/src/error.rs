//! Actionable errors for the K4 Structural Edit Compiler.

use kodai_index::IndexError;
use kodai_safety::PathDenied;
use thiserror::Error;

/// Candidate symbol match returned to help small models recover without guessing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolCandidate {
    /// Symbol name (qualified when nested).
    pub name: String,
    /// Symbol kind (`fn`, `method`, `class`, etc.).
    pub kind: String,
    /// 1-indexed start line.
    pub start_line: u32,
}

impl std::fmt::Display for SymbolCandidate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "`{}` ({}, line {})",
            self.name, self.kind, self.start_line
        )
    }
}

/// Errors produced by [`crate::compile`].
#[derive(Debug, Error)]
pub enum EditError {
    /// Safe-path confinement rejected the target path.
    #[error("Edit rejected (path denied): {0}")]
    PathDenied(#[from] PathDenied),

    /// IO error reading/writing target file.
    #[error("Edit IO error for '{path}': {source}")]
    Io {
        /// Target file path.
        path: String,
        /// Underlying IO error.
        source: std::io::Error,
    },

    /// Read-before-write hash mismatch (file changed since it was read).
    #[error(
        "EDIT REJECTED: '{path}' changed on disk since it was last read.\n\
         Try: call `read_file` on '{path}' again before retrying the edit."
    )]
    StaleHash {
        /// Target file path.
        path: String,
    },

    /// Symbol was not found in the file; lists closest fuzzy matches.
    #[error(
        "EDIT REJECTED: symbol `{symbol}` not found in {file}.\n\
         Closest matches: {candidates_fmt}.\n\
         Try: call `edit` again using one of these names. Do not retype the whole file."
    )]
    SymbolNotFound {
        /// Target file path.
        file: String,
        /// Requested symbol name.
        symbol: String,
        /// Closest matches.
        candidates: Vec<SymbolCandidate>,
        /// Pre-formatted list for display.
        candidates_fmt: String,
    },

    /// Multiple symbols matched; asks the model to disambiguate.
    #[error(
        "EDIT REJECTED: symbol `{symbol}` is ambiguous in {file}.\n\
         Candidates: {candidates_fmt}.\n\
         Try: specify a qualified name (e.g. `Type::method`) or use `replace_lines`."
    )]
    AmbiguousSymbol {
        /// Target file path.
        file: String,
        /// Requested symbol name.
        symbol: String,
        /// Matching candidates.
        candidates: Vec<SymbolCandidate>,
        /// Pre-formatted list for display.
        candidates_fmt: String,
    },

    /// Tree-sitter pre-flight re-parse found newly introduced syntax errors.
    #[error(
        "EDIT REJECTED: edit introduced a syntax error near line {line} in {file}: {snippet}\n\
         Nothing was written. Fix the syntax and call `edit` again."
    )]
    IntroducedSyntaxError {
        /// Target file path.
        file: String,
        /// 1-indexed line of the first new error node.
        line: u32,
        /// Compact snippet around the error.
        snippet: String,
    },

    /// File has no compiled grammar for structural ops; suggests fallback op.
    #[error(
        "EDIT REJECTED: structural op `{op}` is unavailable for '{file}' ({reason}).\n\
         Try: use `search_replace` or `replace_lines` instead."
    )]
    GrammarUnavailable {
        /// Requested operation.
        op: &'static str,
        /// File path.
        file: String,
        /// Reason (`unsupported extension`, `grammar feature disabled`, or `file exceeds parse cap`).
        reason: String,
    },

    /// Invalid edit intent parameters or line range.
    #[error("EDIT REJECTED: {message}")]
    InvalidIntent {
        /// Actionable explanation.
        message: String,
    },

    /// Text search/replace failed to match uniquely.
    #[error("EDIT REJECTED: {message}")]
    MatchFailed {
        /// Actionable explanation.
        message: String,
    },

    /// Underlying parser/index error.
    #[error("Edit parser error: {0}")]
    Index(#[from] IndexError),
}

impl EditError {
    /// Format a candidate list consistently for small-model recovery prompts.
    #[must_use]
    pub fn format_candidates(candidates: &[SymbolCandidate]) -> String {
        if candidates.is_empty() {
            "none found in file".to_string()
        } else {
            candidates
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        }
    }
}
