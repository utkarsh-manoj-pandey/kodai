//! Tool trait, registry, schema validation, workspace confinement, and M01 built-in tools.

#![forbid(unsafe_code)]

pub mod builtin;
pub mod index_tools;

use std::collections::BTreeMap;
use std::io::BufRead;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use kodai_providers::ToolSpec;
use kodai_safety::{resolve, Access, FileFingerprint, PathDenied, SafePath, Workspace};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Maximum bytes read from a single file by `read_file` (256 KiB).
pub const MAX_READ_BYTES: usize = 256 * 1024;
/// Maximum bytes accepted by `write_file` (4 MiB).
pub const MAX_WRITE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum bytes retained per line during streaming reads (64 KiB).
pub const MAX_LINE_BYTES: usize = 64 * 1024;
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

/// Read a single line bounded to `max_line_bytes`, discarding any remainder up to `\n`.
///
/// Returns `Ok(None)` at EOF, or `Ok(Some(truncated))` when a line was read.
pub(crate) fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_line_bytes: usize,
    out: &mut Vec<u8>,
) -> std::io::Result<Option<bool>> {
    out.clear();
    let mut truncated = false;
    let mut saw_any = false;
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            if !saw_any {
                return Ok(None);
            }
            break;
        }
        saw_any = true;
        if let Some(nl) = buf.iter().position(|b| *b == b'\n') {
            let chunk = &buf[..nl];
            let space = max_line_bytes.saturating_sub(out.len());
            let copy_len = chunk.len().min(space);
            out.extend_from_slice(&chunk[..copy_len]);
            if copy_len < chunk.len() {
                truncated = true;
            }
            reader.consume(nl + 1);
            break;
        }
        let len = buf.len();
        let space = max_line_bytes.saturating_sub(out.len());
        let copy_len = len.min(space);
        out.extend_from_slice(&buf[..copy_len]);
        if copy_len < len {
            truncated = true;
        }
        reader.consume(len);
    }
    if !truncated && out.last() == Some(&b'\r') {
        out.pop();
    }
    Ok(Some(truncated))
}

/// Decode a valid UTF-8 prefix from a truncated byte buffer.
pub(crate) fn decode_utf8_prefix(bytes: &[u8]) -> Result<&str, std::str::Utf8Error> {
    match std::str::from_utf8(bytes) {
        Ok(s) => Ok(s),
        Err(err) if err.error_len().is_none() => std::str::from_utf8(&bytes[..err.valid_up_to()]),
        Err(err) => Err(err),
    }
}

/// Smart head/tail truncation keeping beginning and end when exceeding `max_bytes`.
///
/// Cuts on line boundaries when feasible and guarantees `output.len() <= max_bytes`.
#[must_use]
pub fn cap_output_smart(input: &str, max_bytes: usize) -> (String, bool) {
    if input.len() <= max_bytes {
        return (input.to_string(), false);
    }
    if max_bytes == 0 {
        return (String::new(), true);
    }

    // Reserve conservative room for omission marker.
    let approx_marker = format!(
        "\n[... {} lines omitted (output capped at {max_bytes} bytes) ...]\n",
        input.len()
    );
    if max_bytes <= approx_marker.len() + 2 {
        let mut end = max_bytes.min(input.len());
        while end > 0 && !input.is_char_boundary(end) {
            end -= 1;
        }
        return (input[..end].to_string(), true);
    }

    let content_budget = max_bytes - approx_marker.len();
    let head_budget = content_budget / 2;
    let tail_budget = content_budget - head_budget;

    let mut head_end = floor_char_boundary(input, head_budget);
    // Prefer cutting head on a newline boundary inside the second half of head_budget.
    if let Some(nl) = input[..head_end].rfind('\n') {
        if nl >= head_budget / 2 {
            head_end = nl;
        }
    }

    let mut tail_start = ceil_char_boundary(input, input.len().saturating_sub(tail_budget));
    // Prefer starting tail right after a newline boundary inside the first half of tail_budget.
    if let Some(nl) = input[tail_start..].find('\n') {
        if nl <= tail_budget / 2 && tail_start + nl < input.len() {
            tail_start += nl + 1;
        }
    }
    if tail_start < head_end {
        tail_start = head_end;
    }

    loop {
        let omitted_lines = input[head_end..tail_start].lines().count();
        let marker = format!(
            "\n[... {omitted_lines} lines omitted (output capped at {max_bytes} bytes) ...]\n"
        );
        let total = head_end + marker.len() + (input.len() - tail_start);
        if total <= max_bytes {
            let out = format!("{}{marker}{}", &input[..head_end], &input[tail_start..]);
            return (out, true);
        }
        let excess = total - max_bytes;
        if head_end >= excess {
            head_end = floor_char_boundary(input, head_end - excess);
        } else if tail_start + excess <= input.len() {
            tail_start = ceil_char_boundary(input, tail_start + excess);
        } else {
            return (
                input[..floor_char_boundary(input, max_bytes)].to_string(),
                true,
            );
        }
    }
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn ceil_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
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

    /// Validate `args` against the tool's JSON Schema (recursive objects, arrays, bounds, `oneOf`/`anyOf`).
    pub fn validate_args(spec: &ToolSpec, args: &serde_json::Value) -> Result<(), ToolError> {
        if !args.is_object() {
            return Err(ToolError::InvalidArgs {
                message: format!("expected JSON object for tool '{}'", spec.name),
            });
        }
        validate_value(&spec.name, "", &spec.parameters, args)
    }
}

fn validate_value(
    tool_name: &str,
    path: &str,
    schema: &serde_json::Value,
    val: &serde_json::Value,
) -> Result<(), ToolError> {
    let field_label = if path.is_empty() { "root" } else { path };

    if let Some(one_of) = schema.get("oneOf").and_then(|v| v.as_array()) {
        let matches = one_of
            .iter()
            .filter(|branch| validate_value(tool_name, path, branch, val).is_ok())
            .count();
        if matches != 1 {
            return Err(ToolError::InvalidArgs {
                message: format!(
                    "field '{field_label}' for tool '{tool_name}' matched {matches} `oneOf` variants (expected 1)"
                ),
            });
        }
    }

    if let Some(any_of) = schema.get("anyOf").and_then(|v| v.as_array()) {
        let matched = any_of
            .iter()
            .any(|branch| validate_value(tool_name, path, branch, val).is_ok());
        if !matched {
            return Err(ToolError::InvalidArgs {
                message: format!(
                    "field '{field_label}' for tool '{tool_name}' did not match any `anyOf` variant"
                ),
            });
        }
    }

    if let Some(expected_const) = schema.get("const") {
        if val != expected_const {
            return Err(ToolError::InvalidArgs {
                message: format!(
                    "field '{field_label}' expected constant {expected_const}, got {val}"
                ),
            });
        }
    }

    if let Some(expected_type) = schema.get("type").and_then(|v| v.as_str()) {
        let ok = match expected_type {
            "string" => val.is_string(),
            "integer" => val.as_i64().is_some() || val.as_u64().is_some(),
            "number" => val.is_number(),
            "boolean" => val.is_boolean(),
            "array" => val.is_array(),
            "object" => val.is_object(),
            "null" => val.is_null(),
            _ => true,
        };
        if !ok {
            return Err(ToolError::InvalidArgs {
                message: format!(
                    "field '{field_label}' expected type '{expected_type}', got {val}"
                ),
            });
        }
    }

    if let Some(enum_vals) = schema.get("enum").and_then(|v| v.as_array()) {
        if !enum_vals.contains(val) {
            return Err(ToolError::InvalidArgs {
                message: format!(
                    "field '{field_label}' value {val} is not one of allowed values {enum_vals:?}"
                ),
            });
        }
    }

    if let Some(s) = val.as_str() {
        let char_len = s.chars().count();
        if let Some(min_len) = schema.get("minLength").and_then(|v| v.as_u64()) {
            if (char_len as u64) < min_len {
                return Err(ToolError::InvalidArgs {
                    message: format!(
                        "field '{field_label}' length ({char_len}) must be >= {min_len}"
                    ),
                });
            }
        }
        if let Some(max_len) = schema.get("maxLength").and_then(|v| v.as_u64()) {
            if (char_len as u64) > max_len {
                return Err(ToolError::InvalidArgs {
                    message: format!(
                        "field '{field_label}' length ({char_len}) must be <= {max_len}"
                    ),
                });
            }
        }
    }

    if let Some(num) = val.as_number() {
        if let Some(min_num) = schema.get("minimum").and_then(|v| v.as_number()) {
            if cmp_json_numbers(num, min_num) == std::cmp::Ordering::Less {
                return Err(ToolError::InvalidArgs {
                    message: format!("field '{field_label}' ({num}) must be >= {min_num}"),
                });
            }
        }
        if let Some(max_num) = schema.get("maximum").and_then(|v| v.as_number()) {
            if cmp_json_numbers(num, max_num) == std::cmp::Ordering::Greater {
                return Err(ToolError::InvalidArgs {
                    message: format!("field '{field_label}' ({num}) must be <= {max_num}"),
                });
            }
        }
    }

    if let Some(arr) = val.as_array() {
        if let Some(min_items) = schema.get("minItems").and_then(|v| v.as_u64()) {
            if (arr.len() as u64) < min_items {
                return Err(ToolError::InvalidArgs {
                    message: format!(
                        "array field '{field_label}' length ({}) must be >= {min_items}",
                        arr.len()
                    ),
                });
            }
        }
        if let Some(max_items) = schema.get("maxItems").and_then(|v| v.as_u64()) {
            if (arr.len() as u64) > max_items {
                return Err(ToolError::InvalidArgs {
                    message: format!(
                        "array field '{field_label}' length ({}) must be <= {max_items}",
                        arr.len()
                    ),
                });
            }
        }
        if let Some(item_schema) = schema.get("items") {
            for (idx, elem) in arr.iter().enumerate() {
                let item_path = format!("{field_label}[{idx}]");
                validate_value(tool_name, &item_path, item_schema, elem)?;
            }
        }
    }

    if let Some(obj) = val.as_object() {
        if let Some(required) = schema.get("required").and_then(|v| v.as_array()) {
            for req in required {
                if let Some(field) = req.as_str() {
                    if !obj.contains_key(field) {
                        return Err(ToolError::InvalidArgs {
                            message: format!(
                                "missing required field '{field}' for tool '{tool_name}'"
                            ),
                        });
                    }
                }
            }
        }

        let props = schema.get("properties").and_then(|v| v.as_object());
        let disallow_extra =
            schema.get("additionalProperties").and_then(|v| v.as_bool()) == Some(false);

        if let Some(props_map) = props {
            for (k, child_val) in obj {
                let Some(child_schema) = props_map.get(k) else {
                    if disallow_extra {
                        return Err(ToolError::InvalidArgs {
                            message: format!(
                                "unknown field '{k}' for tool '{tool_name}' (allowed: {})",
                                props_map.keys().cloned().collect::<Vec<_>>().join(", ")
                            ),
                        });
                    }
                    continue;
                };
                let child_path = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                validate_value(tool_name, &child_path, child_schema, child_val)?;
            }
        } else if disallow_extra && !obj.is_empty() {
            return Err(ToolError::InvalidArgs {
                message: format!("field '{field_label}' does not allow additional properties"),
            });
        }
    }

    Ok(())
}

fn cmp_json_numbers(a: &serde_json::Number, b: &serde_json::Number) -> std::cmp::Ordering {
    if let (Some(ai), Some(bi)) = (a.as_i64(), b.as_i64()) {
        return ai.cmp(&bi);
    }
    if let (Some(au), Some(bu)) = (a.as_u64(), b.as_u64()) {
        return au.cmp(&bu);
    }
    if let (Some(ai), Some(bu)) = (a.as_i64(), b.as_u64()) {
        return if ai < 0 {
            std::cmp::Ordering::Less
        } else {
            (ai as u64).cmp(&bu)
        };
    }
    if let (Some(au), Some(bi)) = (a.as_u64(), b.as_i64()) {
        return if bi < 0 {
            std::cmp::Ordering::Greater
        } else {
            au.cmp(&(bi as u64))
        };
    }
    let af = a.as_f64().unwrap_or(0.0);
    let bf = b.as_f64().unwrap_or(0.0);
    af.partial_cmp(&bf).unwrap_or(std::cmp::Ordering::Equal)
}
