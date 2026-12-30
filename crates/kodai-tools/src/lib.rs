//! Tool trait, registry, schema validation, workspace confinement, and M01 built-in tools.

#![forbid(unsafe_code)]

pub mod builtin;
pub mod index_tools;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use kodai_providers::ToolSpec;
use kodai_safety::{resolve, Access, FileFingerprint, PathDenied, SafePath, Workspace};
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

/// Shared execution context passed to tools, backed by [`kodai_safety::Workspace`].
#[derive(Debug, Clone)]
pub struct ToolContext {
    /// Canonical workspace root.
    pub workspace: PathBuf,
    /// Shared safety guard enforcing path confinement, protected paths, and read-before-write hashes.
    guard: Workspace,
}

impl ToolContext {
    /// Create a new [`ToolContext`] rooted at `workspace`.
    pub fn new(workspace: PathBuf) -> Result<Self, ToolError> {
        let guard = Workspace::new(workspace).map_err(map_path_denied)?;
        let root = guard.root.clone();
        Ok(Self {
            workspace: root,
            guard,
        })
    }

    /// Borrow the underlying [`kodai_safety::Workspace`] guard.
    #[must_use]
    pub fn guard(&self) -> &Workspace {
        &self.guard
    }

    /// Record a verified read fingerprint for `path`.
    pub fn mark_read_safe(&self, safe: &SafePath, fingerprint: FileFingerprint) {
        self.guard.record_read(safe, fingerprint);
    }

    /// Record that `safe` was created in this session with `fingerprint`.
    pub fn mark_created_safe(&self, safe: &SafePath, fingerprint: FileFingerprint) {
        self.guard.record_created(safe, fingerprint);
    }

    /// Verify `safe` was read/created in this session and has not changed on disk.
    pub fn verify_unchanged_for_write(&self, safe: &SafePath) -> Result<(), ToolError> {
        self.guard
            .verify_unchanged_for_write(safe)
            .map_err(map_path_denied)
    }

    /// Resolve a user/model-supplied path safely via [`kodai_safety::resolve`].
    pub fn resolve_safe(&self, raw: &str, access: Access) -> Result<SafePath, ToolError> {
        resolve(&self.guard, raw, access).map_err(map_path_denied)
    }

    /// Resolve an existing path safely for read access (enforcing `ProtectedPaths`).
    pub fn resolve_existing_path(&self, raw: &str) -> Result<PathBuf, ToolError> {
        self.resolve_safe(raw, Access::Read)
            .map(SafePath::into_path_buf)
    }

    /// Resolve a target path safely for create/write access (enforcing `ProtectedPaths`).
    pub fn resolve_write_path(&self, raw: &str) -> Result<PathBuf, ToolError> {
        self.resolve_safe(raw, Access::Create)
            .map(SafePath::into_path_buf)
    }
}

fn map_path_denied(err: PathDenied) -> ToolError {
    match err {
        PathDenied::ReadBeforeWrite { path } => ToolError::ReadBeforeWrite { path },
        PathDenied::OutsideWorkspace { input } => ToolError::PathEscape { path: input },
        other => ToolError::Execution {
            message: other.to_string(),
        },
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
        reg.register(Arc::new(index_tools::VerifyTool));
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
                if let Some(enum_vals) = schema.get("enum").and_then(|v| v.as_array()) {
                    if !enum_vals.contains(val) {
                        return Err(ToolError::InvalidArgs {
                            message: format!(
                                "field '{k}' value {val} is not one of allowed values {enum_vals:?}"
                            ),
                        });
                    }
                }
                if let Some(n) = val.as_i64() {
                    if let Some(min) = schema.get("minimum").and_then(|v| v.as_i64()) {
                        if n < min {
                            return Err(ToolError::InvalidArgs {
                                message: format!("field '{k}' ({n}) must be >= {min}"),
                            });
                        }
                    }
                    if let Some(max) = schema.get("maximum").and_then(|v| v.as_i64()) {
                        if n > max {
                            return Err(ToolError::InvalidArgs {
                                message: format!("field '{k}' ({n}) must be <= {max}"),
                            });
                        }
                    }
                }
                if let (Some(arr), Some(item_type)) = (
                    val.as_array(),
                    schema
                        .get("items")
                        .and_then(|i| i.get("type"))
                        .and_then(|t| t.as_str()),
                ) {
                    for elem in arr {
                        let item_ok = match item_type {
                            "string" => elem.is_string(),
                            "integer" => elem.as_i64().is_some() || elem.as_u64().is_some(),
                            "boolean" => elem.is_boolean(),
                            "object" => elem.is_object(),
                            _ => true,
                        };
                        if !item_ok {
                            return Err(ToolError::InvalidArgs {
                                message: format!(
                                    "array field '{k}' element {elem} expected type '{item_type}'"
                                ),
                            });
                        }
                    }
                }
            }
        }

        Ok(())
    }
}
