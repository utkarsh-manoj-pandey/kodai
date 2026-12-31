//! Supported languages, lazy grammar loading, and bundled `.scm` queries.

use std::ops::ControlFlow;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tree_sitter::{Language, ParseOptions, Parser, Query, Tree};

use crate::error::IndexError;

/// Timeout for a single tree-sitter parse to prevent pathological inputs from stalling.
const PARSE_TIMEOUT: Duration = Duration::from_micros(500_000);

/// Known source languages for indexing and structural editing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LanguageId {
    /// Rust (`.rs`)
    Rust,
    /// Python (`.py`, `.pyi`)
    Python,
    /// JavaScript (`.js`, `.mjs`, `.cjs`, `.jsx`)
    JavaScript,
    /// TypeScript (`.ts`, `.mts`, `.cts`)
    TypeScript,
    /// TypeScript JSX (`.tsx`)
    Tsx,
    /// Go (`.go`)
    Go,
}

impl LanguageId {
    /// Detect language from a file path's extension.
    #[must_use]
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "rs" => Some(Self::Rust),
            "py" | "pyi" => Some(Self::Python),
            "js" | "mjs" | "cjs" | "jsx" => Some(Self::JavaScript),
            "ts" | "mts" | "cts" => Some(Self::TypeScript),
            "tsx" => Some(Self::Tsx),
            "go" => Some(Self::Go),
            _ => None,
        }
    }

    /// Stable string identifier stored in SQLite (`files.lang`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Python => "python",
            Self::JavaScript => "javascript",
            Self::TypeScript => "typescript",
            Self::Tsx => "tsx",
            Self::Go => "go",
        }
    }

    /// Parse a stored language string back into [`LanguageId`].
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "rust" | "rs" => Some(Self::Rust),
            "python" | "py" => Some(Self::Python),
            "javascript" | "js" => Some(Self::JavaScript),
            "typescript" | "ts" => Some(Self::TypeScript),
            "tsx" => Some(Self::Tsx),
            "go" | "golang" => Some(Self::Go),
            _ => None,
        }
    }

    /// Return all known language IDs.
    #[must_use]
    pub const fn all() -> [Self; 6] {
        [
            Self::Rust,
            Self::Python,
            Self::JavaScript,
            Self::TypeScript,
            Self::Tsx,
            Self::Go,
        ]
    }

    /// Whether this binary was compiled with the tree-sitter grammar for this language.
    #[must_use]
    pub fn is_grammar_compiled(self) -> bool {
        load_language(self).is_some()
    }

    /// Lazily load and cache the [`tree_sitter::Language`] if compiled in.
    #[must_use]
    pub fn language(self) -> Option<&'static Language> {
        load_language(self)
    }

    /// Bundled tree-sitter symbol extraction query.
    #[must_use]
    pub const fn symbols_query(self) -> &'static str {
        match self {
            Self::Rust => include_str!("../queries/rust/symbols.scm"),
            Self::Python => include_str!("../queries/python/symbols.scm"),
            Self::JavaScript => include_str!("../queries/javascript/symbols.scm"),
            Self::TypeScript | Self::Tsx => include_str!("../queries/typescript/symbols.scm"),
            Self::Go => include_str!("../queries/go/symbols.scm"),
        }
    }

    /// Bundled tree-sitter import extraction query.
    #[must_use]
    pub const fn imports_query(self) -> &'static str {
        match self {
            Self::Rust => include_str!("../queries/rust/imports.scm"),
            Self::Python => include_str!("../queries/python/imports.scm"),
            Self::JavaScript => include_str!("../queries/javascript/imports.scm"),
            Self::TypeScript | Self::Tsx => include_str!("../queries/typescript/imports.scm"),
            Self::Go => include_str!("../queries/go/imports.scm"),
        }
    }

    /// Lazily compiled symbols [`Query`] (compiled once per language).
    #[must_use]
    pub fn compiled_symbols_query(self) -> Option<&'static Query> {
        cached_query(self, true)
    }

    /// Lazily compiled imports [`Query`] (compiled once per language).
    #[must_use]
    pub fn compiled_imports_query(self) -> Option<&'static Query> {
        cached_query(self, false)
    }

    /// Parse `source` into a tree-sitter [`Tree`] using a transient parser.
    ///
    /// Returns `Ok(None)` when the grammar feature is not compiled into this binary.
    pub fn parse_source(self, source: &str) -> Result<Option<Tree>, IndexError> {
        let Some(lang) = self.language() else {
            return Ok(None);
        };
        let mut parser = Parser::new();
        parser.set_language(lang).map_err(|err| IndexError::Parse {
            lang: self.as_str().to_string(),
            message: format!("failed to load grammar: {err}"),
        })?;
        let deadline = Instant::now() + PARSE_TIMEOUT;
        let mut on_progress = |_: &tree_sitter::ParseState| {
            if Instant::now() >= deadline {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        };
        let src_bytes = source.as_bytes();
        let mut read_cb = |byte: usize, _| {
            if byte < src_bytes.len() {
                &src_bytes[byte..]
            } else {
                &[]
            }
        };
        let opts = ParseOptions::new().progress_callback(&mut on_progress);
        let tree = parser
            .parse_with_options(&mut read_cb, None, Some(opts))
            .ok_or_else(|| IndexError::Parse {
                lang: self.as_str().to_string(),
                message: "parser returned no syntax tree (or timed out)".to_string(),
            })?;
        Ok(Some(tree))
    }

    /// Comment prefix used for simple doc-comment attachment heuristics.
    #[must_use]
    pub const fn line_comment_prefixes(self) -> &'static [&'static str] {
        match self {
            Self::Rust => &["///", "//!", "//", "#["],
            Self::Python => &["#", "@"],
            Self::JavaScript | Self::TypeScript | Self::Tsx => &["//", "/*", "*", "@"],
            Self::Go => &["//"],
        }
    }
}

/// Lazily initialized grammar slots (~1–3 MiB per grammar only when first touched).
#[must_use]
fn load_language(lang: LanguageId) -> Option<&'static Language> {
    match lang {
        LanguageId::Rust => {
            static CELL: OnceLock<Option<Language>> = OnceLock::new();
            CELL.get_or_init(|| {
                #[cfg(feature = "lang-rust")]
                {
                    Some(tree_sitter_rust::LANGUAGE.into())
                }
                #[cfg(not(feature = "lang-rust"))]
                {
                    None
                }
            })
            .as_ref()
        }
        LanguageId::Python => {
            static CELL: OnceLock<Option<Language>> = OnceLock::new();
            CELL.get_or_init(|| {
                #[cfg(feature = "lang-python")]
                {
                    Some(tree_sitter_python::LANGUAGE.into())
                }
                #[cfg(not(feature = "lang-python"))]
                {
                    None
                }
            })
            .as_ref()
        }
        LanguageId::JavaScript => {
            static CELL: OnceLock<Option<Language>> = OnceLock::new();
            CELL.get_or_init(|| {
                #[cfg(feature = "lang-js")]
                {
                    Some(tree_sitter_javascript::LANGUAGE.into())
                }
                #[cfg(not(feature = "lang-js"))]
                {
                    None
                }
            })
            .as_ref()
        }
        LanguageId::TypeScript => {
            static CELL: OnceLock<Option<Language>> = OnceLock::new();
            CELL.get_or_init(|| {
                #[cfg(feature = "lang-ts")]
                {
                    Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
                }
                #[cfg(not(feature = "lang-ts"))]
                {
                    None
                }
            })
            .as_ref()
        }
        LanguageId::Tsx => {
            static CELL: OnceLock<Option<Language>> = OnceLock::new();
            CELL.get_or_init(|| {
                #[cfg(feature = "lang-ts")]
                {
                    Some(tree_sitter_typescript::LANGUAGE_TSX.into())
                }
                #[cfg(not(feature = "lang-ts"))]
                {
                    None
                }
            })
            .as_ref()
        }
        LanguageId::Go => {
            static CELL: OnceLock<Option<Language>> = OnceLock::new();
            CELL.get_or_init(|| {
                #[cfg(feature = "lang-go")]
                {
                    Some(tree_sitter_go::LANGUAGE.into())
                }
                #[cfg(not(feature = "lang-go"))]
                {
                    None
                }
            })
            .as_ref()
        }
    }
}

/// Return the list of languages whose grammars are compiled into this binary.
#[must_use]
pub fn compiled_languages() -> Vec<LanguageId> {
    LanguageId::all()
        .into_iter()
        .filter(|l| l.is_grammar_compiled())
        .collect()
}

fn cached_query(lang: LanguageId, is_symbols: bool) -> Option<&'static Query> {
    let build = |l: LanguageId| -> Option<Query> {
        let grammar = l.language()?;
        let src = if is_symbols {
            l.symbols_query()
        } else {
            l.imports_query()
        };
        match Query::new(grammar, src) {
            Ok(q) => Some(q),
            Err(err) => {
                tracing::warn!(
                    lang = l.as_str(),
                    is_symbols,
                    error = %err,
                    "failed to compile tree-sitter query"
                );
                None
            }
        }
    };
    match (lang, is_symbols) {
        (LanguageId::Rust, true) => {
            static C: OnceLock<Option<Query>> = OnceLock::new();
            C.get_or_init(|| build(lang)).as_ref()
        }
        (LanguageId::Rust, false) => {
            static C: OnceLock<Option<Query>> = OnceLock::new();
            C.get_or_init(|| build(lang)).as_ref()
        }
        (LanguageId::Python, true) => {
            static C: OnceLock<Option<Query>> = OnceLock::new();
            C.get_or_init(|| build(lang)).as_ref()
        }
        (LanguageId::Python, false) => {
            static C: OnceLock<Option<Query>> = OnceLock::new();
            C.get_or_init(|| build(lang)).as_ref()
        }
        (LanguageId::JavaScript, true) => {
            static C: OnceLock<Option<Query>> = OnceLock::new();
            C.get_or_init(|| build(lang)).as_ref()
        }
        (LanguageId::JavaScript, false) => {
            static C: OnceLock<Option<Query>> = OnceLock::new();
            C.get_or_init(|| build(lang)).as_ref()
        }
        (LanguageId::TypeScript, true) => {
            static C: OnceLock<Option<Query>> = OnceLock::new();
            C.get_or_init(|| build(lang)).as_ref()
        }
        (LanguageId::TypeScript, false) => {
            static C: OnceLock<Option<Query>> = OnceLock::new();
            C.get_or_init(|| build(lang)).as_ref()
        }
        (LanguageId::Tsx, true) => {
            static C: OnceLock<Option<Query>> = OnceLock::new();
            C.get_or_init(|| build(lang)).as_ref()
        }
        (LanguageId::Tsx, false) => {
            static C: OnceLock<Option<Query>> = OnceLock::new();
            C.get_or_init(|| build(lang)).as_ref()
        }
        (LanguageId::Go, true) => {
            static C: OnceLock<Option<Query>> = OnceLock::new();
            C.get_or_init(|| build(lang)).as_ref()
        }
        (LanguageId::Go, false) => {
            static C: OnceLock<Option<Query>> = OnceLock::new();
            C.get_or_init(|| build(lang)).as_ref()
        }
    }
}
