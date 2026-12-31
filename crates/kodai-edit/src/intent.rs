//! K4 `EditIntent` DSL and JSON schema matching `docs/PROMPT_TEMPLATES.md` §5.

use serde::{Deserialize, Serialize};
use serde_json::json;

/// Structural or fallback edit intent issued by the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum EditIntent {
    /// Replace the body block of a symbol (preserving its signature and decorators).
    ReplaceSymbolBody {
        /// Workspace-relative file path.
        file: String,
        /// Symbol name or qualified `Type::method` / `Class.method`.
        symbol: String,
        /// Replacement body content.
        new_body: String,
    },
    /// Insert code immediately after a symbol definition.
    InsertAfterSymbol {
        /// Workspace-relative file path.
        file: String,
        /// Target symbol name.
        symbol: String,
        /// Code snippet to insert.
        code: String,
    },
    /// Insert code immediately before a symbol definition (before attached doc comments).
    InsertBeforeSymbol {
        /// Workspace-relative file path.
        file: String,
        /// Target symbol name.
        symbol: String,
        /// Code snippet to insert.
        code: String,
    },
    /// Delete a symbol definition (including attached doc comments/attributes).
    DeleteSymbol {
        /// Workspace-relative file path.
        file: String,
        /// Target symbol name.
        symbol: String,
    },
    /// Add an import line/statement to the file (idempotent if already present).
    AddImport {
        /// Workspace-relative file path.
        file: String,
        /// Full import statement (e.g. `use std::fmt;` or `import os`).
        import: String,
    },
    /// Rename a symbol within the file (word-boundary safe; LSP cross-file rename added in M11).
    RenameSymbol {
        /// Workspace-relative file path.
        file: String,
        /// Existing symbol name.
        symbol: String,
        /// New identifier name.
        to: String,
    },
    /// Fallback 1-indexed inclusive line range replacement.
    ReplaceLines {
        /// Workspace-relative file path.
        file: String,
        /// 1-indexed start line (inclusive).
        from_line: u32,
        /// 1-indexed end line (inclusive).
        to_line: u32,
        /// Replacement text.
        text: String,
    },
    /// Fallback whitespace-tolerant search/replace edit.
    SearchReplace {
        /// Workspace-relative file path.
        file: String,
        /// Existing block to match uniquely.
        search: String,
        /// Replacement block.
        replace: String,
    },
    /// Create a brand-new file with `content`.
    CreateFile {
        /// Workspace-relative file path.
        file: String,
        /// Full file content.
        content: String,
    },
}

impl EditIntent {
    /// Return the workspace-relative target path.
    #[must_use]
    pub fn file(&self) -> &str {
        match self {
            Self::ReplaceSymbolBody { file, .. }
            | Self::InsertAfterSymbol { file, .. }
            | Self::InsertBeforeSymbol { file, .. }
            | Self::DeleteSymbol { file, .. }
            | Self::AddImport { file, .. }
            | Self::RenameSymbol { file, .. }
            | Self::ReplaceLines { file, .. }
            | Self::SearchReplace { file, .. }
            | Self::CreateFile { file, .. } => file,
        }
    }

    /// Return the stable snake_case op tag.
    #[must_use]
    pub const fn op_name(&self) -> &'static str {
        match self {
            Self::ReplaceSymbolBody { .. } => "replace_symbol_body",
            Self::InsertAfterSymbol { .. } => "insert_after_symbol",
            Self::InsertBeforeSymbol { .. } => "insert_before_symbol",
            Self::DeleteSymbol { .. } => "delete_symbol",
            Self::AddImport { .. } => "add_import",
            Self::RenameSymbol { .. } => "rename_symbol",
            Self::ReplaceLines { .. } => "replace_lines",
            Self::SearchReplace { .. } => "search_replace",
            Self::CreateFile { .. } => "create_file",
        }
    }
}

/// Strict per-operation `oneOf` JSON Schema for grammar-constrained decoding of [`EditIntent`].
#[must_use]
pub fn edit_intent_json_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "oneOf": [
            {
                "type": "object",
                "required": ["op", "file", "symbol", "new_body"],
                "additionalProperties": false,
                "properties": {
                    "op": { "type": "string", "const": "replace_symbol_body" },
                    "file": { "type": "string" },
                    "symbol": { "type": "string", "description": "Name or Qualified::name of the target symbol" },
                    "new_body": { "type": "string" }
                }
            },
            {
                "type": "object",
                "required": ["op", "file", "symbol", "code"],
                "additionalProperties": false,
                "properties": {
                    "op": { "type": "string", "const": "insert_after_symbol" },
                    "file": { "type": "string" },
                    "symbol": { "type": "string", "description": "Name or Qualified::name of the target symbol" },
                    "code": { "type": "string" }
                }
            },
            {
                "type": "object",
                "required": ["op", "file", "symbol", "code"],
                "additionalProperties": false,
                "properties": {
                    "op": { "type": "string", "const": "insert_before_symbol" },
                    "file": { "type": "string" },
                    "symbol": { "type": "string", "description": "Name or Qualified::name of the target symbol" },
                    "code": { "type": "string" }
                }
            },
            {
                "type": "object",
                "required": ["op", "file", "symbol"],
                "additionalProperties": false,
                "properties": {
                    "op": { "type": "string", "const": "delete_symbol" },
                    "file": { "type": "string" },
                    "symbol": { "type": "string", "description": "Name or Qualified::name of the target symbol" }
                }
            },
            {
                "type": "object",
                "required": ["op", "file", "import"],
                "additionalProperties": false,
                "properties": {
                    "op": { "type": "string", "const": "add_import" },
                    "file": { "type": "string" },
                    "import": { "type": "string" }
                }
            },
            {
                "type": "object",
                "required": ["op", "file", "symbol", "to"],
                "additionalProperties": false,
                "properties": {
                    "op": { "type": "string", "const": "rename_symbol" },
                    "file": { "type": "string" },
                    "symbol": { "type": "string", "description": "Name or Qualified::name of the target symbol" },
                    "to": { "type": "string" }
                }
            },
            {
                "type": "object",
                "required": ["op", "file", "from_line", "to_line", "text"],
                "additionalProperties": false,
                "properties": {
                    "op": { "type": "string", "const": "replace_lines" },
                    "file": { "type": "string" },
                    "from_line": { "type": "integer", "minimum": 1 },
                    "to_line": { "type": "integer", "minimum": 1 },
                    "text": { "type": "string" }
                }
            },
            {
                "type": "object",
                "required": ["op", "file", "search", "replace"],
                "additionalProperties": false,
                "properties": {
                    "op": { "type": "string", "const": "search_replace" },
                    "file": { "type": "string" },
                    "search": { "type": "string" },
                    "replace": { "type": "string" }
                }
            },
            {
                "type": "object",
                "required": ["op", "file", "content"],
                "additionalProperties": false,
                "properties": {
                    "op": { "type": "string", "const": "create_file" },
                    "file": { "type": "string" },
                    "content": { "type": "string" }
                }
            }
        ]
    })
}
