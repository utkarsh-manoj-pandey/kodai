//! Tool trait, registry, schema validation, workspace confinement, and M01 built-in tools.

#![forbid(unsafe_code)]

pub mod builtin;
pub mod index_tools;

use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use kodai_providers::ToolSpec;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Maximum bytes read from a single file by `read_file` (256 KiB).
pub const MAX_READ_BYTES: usize = 256 * 1024;
/// Maximum bytes returned by any tool observation before smart head/tail truncation (32 KiB).
pub const MAX_TOOL_OUTPUT_BYTES: usize = 32 * 1024;
/// Maximum directory entries returned by `list_dir`.
pub const MAX_LIST_ENTRIES: usize = 500;
/// Maximum search matches returned by `search`.
pub const MAX_SEARCH_RESULTS: usize = 100;

/// Risk classification for permission checks and blast-radius display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskClass {
    /// Read-only inspection.
    ReadOnly,
    /// Creates or modifies workspace files.
    Mutate,
    /// Deletes files or runs external commands.
    Destructive,
}

/// Shared execution context passed to tools.
#[derive(Debug, Clone)]
pub struct ToolContext {
    /// Canonical workspace root.
    pub workspace: PathBuf,
    /// Files read or created in this session (for read-before-write enforcement).
    read_files: Arc<Mutex<HashSet<PathBuf>>>,
}

impl ToolContext {
    /// Create a new [`ToolContext`] rooted at `workspace`.
    pub fn new(workspace: PathBuf) -> Result<Self, ToolError> {
        let canonical = dunce::canonicalize(&workspace).map_err(|e| ToolError::InvalidArgs {
            message: format!("workspace '{}' is not accessible: {e}", workspace.display()),
        })?;
        Ok(Self {
            workspace: canonical,
            read_files: Arc::new(Mutex::new(HashSet::new())),
        })
    }

    /// Record that `rel_or_abs` was read or created in this session.
    pub fn mark_read(&self, path: &Path) {
        if let Ok(mut guard) = self.read_files.lock() {
            guard.insert(path.to_path_buf());
        }
    }

    /// Check whether `path` has been read or created in this session.
    #[must_use]
    pub fn was_read(&self, path: &Path) -> bool {
        self.read_files
            .lock()
            .map(|g| g.contains(path))
            .unwrap_or(false)
    }

    /// Resolve a user/model-supplied relative path safely inside [`Self::workspace`].
    pub fn resolve_existing_path(&self, raw: &str) -> Result<PathBuf, ToolError> {
        let candidate = self.join_confined(raw)?;
        let canonical = dunce::canonicalize(&candidate).map_err(|e| ToolError::Execution {
            message: format!("cannot access '{raw}': {e}"),
        })?;
        if !canonical.starts_with(&self.workspace) {
            return Err(ToolError::PathEscape {
                path: raw.to_string(),
            });
        }
        Ok(canonical)
    }

    /// Resolve a target path for writing (parent must exist or be creatable inside workspace).
    pub fn resolve_write_path(&self, raw: &str) -> Result<PathBuf, ToolError> {
        let candidate = self.join_confined(raw)?;
        if candidate.exists() {
            let canonical = dunce::canonicalize(&candidate).map_err(|e| ToolError::Execution {
                message: format!("cannot access '{raw}': {e}"),
            })?;
            if !canonical.starts_with(&self.workspace) {
                return Err(ToolError::PathEscape {
                    path: raw.to_string(),
                });
            }
            return Ok(canonical);
        }
        // Check nearest existing ancestor is inside workspace (blocks symlink escape).
        let mut ancestor = candidate.parent();
        while let Some(dir) = ancestor {
            if dir.exists() {
                let canonical_dir = dunce::canonicalize(dir).map_err(|e| ToolError::Execution {
                    message: format!("cannot access parent of '{raw}': {e}"),
                })?;
                if !canonical_dir.starts_with(&self.workspace) {
                    return Err(ToolError::PathEscape {
                        path: raw.to_string(),
                    });
                }
                break;
            }
            ancestor = dir.parent();
        }
        Ok(candidate)
    }

    fn join_confined(&self, raw: &str) -> Result<PathBuf, ToolError> {
        if raw.trim().is_empty() {
            return Err(ToolError::InvalidArgs {
                message: "path cannot be empty".to_string(),
            });
        }
        let p = Path::new(raw);
        if p.is_absolute() {
            return Err(ToolError::PathEscape {
                path: raw.to_string(),
            });
        }
        let mut rel = PathBuf::new();
        for comp in p.components() {
            match comp {
                Component::Normal(c) => rel.push(c),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(ToolError::PathEscape {
                        path: raw.to_string(),
                    });
                }
            }
        }
        Ok(self.workspace.join(rel))
    }
}

/// Output produced by executing a tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolOutput {
    /// Text output for the model (capped).
    pub content: String,
    /// Optional human-readable preview (e.g. unified diff for approvals).
    pub preview: Option<String>,
    /// True if output was truncated to fit [`MAX_TOOL_OUTPUT_BYTES`].
    pub truncated: bool,
    /// True if this tool signals task completion (`finish`).
    pub is_finish: bool,
}

impl ToolOutput {
    /// Construct a standard tool output, applying smart head/tail truncation if oversized.
    #[must_use]
    pub fn text(raw: String) -> Self {
        let (content, truncated) = cap_output_smart(&raw, MAX_TOOL_OUTPUT_BYTES);
        Self {
            content,
            preview: None,
            truncated,
            is_finish: false,
        }
    }
}

/// Smart head/tail truncation keeping beginning and end when exceeding `max_bytes`.
#[must_use]
pub fn cap_output_smart(input: &str, max_bytes: usize) -> (String, bool) {
    if input.len() <= max_bytes {
        return (input.to_string(), false);
    }
    let head_budget = max_bytes / 2;
    let tail_budget = max_bytes.saturating_sub(head_budget + 80);

    let mut head_end = head_budget.min(input.len());
    while head_end > 0 && !input.is_char_boundary(head_end) {
        head_end -= 1;
    }

    let mut tail_start = input.len().saturating_sub(tail_budget);
    while tail_start < input.len() && !input.is_char_boundary(tail_start) {
        tail_start += 1;
    }

    let omitted_lines = input[head_end..tail_start].lines().count();
    let out = format!(
        "{}\n[... {omitted_lines} lines omitted (output capped at {max_bytes} bytes) ...]\n{}",
        &input[..head_end],
        &input[tail_start..]
    );
    (out, true)
}

/// Tool execution and validation errors.
#[derive(Debug, Error)]
pub enum ToolError {
    /// Arguments failed JSON schema or semantic validation.
    #[error("Invalid tool arguments: {message}")]
    InvalidArgs {
        /// Precise description of what field/type was expected.
        message: String,
    },

    /// Path escaped workspace confinement.
    #[error("Path '{path}' escapes workspace root or uses disallowed components.")]
    PathEscape {
        /// Offending path string.
        path: String,
    },

    /// File was not read before attempting to edit.
    #[error("Read-before-write violation: read '{path}' with `read_file` before editing it.")]
    ReadBeforeWrite {
        /// Path string.
        path: String,
    },

    /// General execution failure.
    #[error("{message}")]
    Execution {
        /// Actionable error message.
        message: String,
    },
}

/// Trait implemented by every Kodai tool.
#[async_trait]
pub trait Tool: Send + Sync {
    /// JSON schema specification for the model.
    fn spec(&self) -> ToolSpec;
    /// Risk class for the given arguments.
    fn risk(&self, args: &serde_json::Value) -> RiskClass;
    /// Optional human-readable preview before execution (e.g. diff for `edit`).
    fn preview(&self, _ctx: &ToolContext, _args: &serde_json::Value) -> Option<String> {
        None
    }
    /// Execute the tool.
    async fn run(
        &self,
        ctx: &ToolContext,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError>;
}

/// Registry of available tools with schema validation.
#[derive(Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
}

impl ToolRegistry {
    /// Create a registry pre-populated with all M01 built-in tools plus M04 index/structural tools.
    #[must_use]
    pub fn with_builtins() -> Self {
        let mut reg = Self::default();
        reg.register(Arc::new(builtin::ListDirTool));
        reg.register(Arc::new(builtin::ReadFileTool));
        reg.register(Arc::new(builtin::SearchTool));
        reg.register(Arc::new(builtin::EditTool));
        reg.register(Arc::new(builtin::WriteFileTool));
        reg.register(Arc::new(builtin::FinishTool));
        reg.register(Arc::new(index_tools::ReadSymbolTool));
        reg.register(Arc::new(index_tools::ReadRangeTool));
        reg.register(Arc::new(index_tools::SearchSymbolsTool));
        reg.register(Arc::new(index_tools::FindReferencesTool));
        reg.register(Arc::new(index_tools::StructuralEditTool));
        reg
    }

    /// Register a tool.
    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        let name = tool.spec().name.clone();
        self.tools.insert(name, tool);
    }

    /// Look up a tool by name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    /// Return all tool specs for LLM requests.
    #[must_use]
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools.values().map(|t| t.spec()).collect()
    }

    /// Return sorted tool names.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.tools.keys().cloned().collect()
    }

    /// Validate `args` against the tool's JSON Schema (`required`, `properties`, `additionalProperties`).
    pub fn validate_args(spec: &ToolSpec, args: &serde_json::Value) -> Result<(), ToolError> {
        let obj = args.as_object().ok_or_else(|| ToolError::InvalidArgs {
            message: format!("expected JSON object for tool '{}'", spec.name),
        })?;

        if let Some(required) = spec.parameters.get("required").and_then(|v| v.as_array()) {
            for req in required {
                if let Some(field) = req.as_str() {
                    if !obj.contains_key(field) {
                        return Err(ToolError::InvalidArgs {
                            message: format!(
                                "missing required field '{field}' for tool '{}'",
                                spec.name
                            ),
                        });
                    }
                }
            }
        }

        let props = spec
            .parameters
            .get("properties")
            .and_then(|v| v.as_object());
        let disallow_extra = spec
            .parameters
            .get("additionalProperties")
            .and_then(|v| v.as_bool())
            == Some(false);

        if let Some(props_map) = props {
            for (k, val) in obj {
                let Some(schema) = props_map.get(k) else {
                    if disallow_extra {
                        return Err(ToolError::InvalidArgs {
                            message: format!(
                                "unknown field '{k}' for tool '{}' (allowed: {})",
                                spec.name,
                                props_map.keys().cloned().collect::<Vec<_>>().join(", ")
                            ),
                        });
                    }
                    continue;
                };
                if let Some(expected_type) = schema.get("type").and_then(|v| v.as_str()) {
                    let ok = match expected_type {
                        "string" => val.is_string(),
                        "integer" => val.as_i64().is_some() || val.as_u64().is_some(),
                        "boolean" => val.is_boolean(),
                        "array" => val.is_array(),
                        "object" => val.is_object(),
                        _ => true,
                    };
                    if !ok {
                        return Err(ToolError::InvalidArgs {
                            message: format!(
                                "field '{k}' expected type '{expected_type}', got {val}"
                            ),
                        });
                    }
                }
            }
        }

        Ok(())
    }
}
