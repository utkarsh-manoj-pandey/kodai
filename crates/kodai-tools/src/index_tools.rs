//! Index-backed retrieval tools (`read_symbol`, `read_range`, `search_symbols`, `find_references`)
//! and K4 structural edit tool (`structural_edit`).

use std::fs;
use std::io::{BufReader, Cursor, Read};
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use kodai_edit::{
    apply as apply_edit, compile as compile_edit, edit_intent_json_schema, EditIntent,
    MAX_PARSE_BYTES,
};
use kodai_index::{
    extract_file, index_workspace, IndexController, IndexStore, IndexerConfig, LanguageId,
};
use kodai_providers::ToolSpec;
use kodai_safety::{open_verified_read, Access, FileFingerprint};
use kodai_verify::{run_tiered_verify, ChangeSet, ToolchainsTable, VerifyCtx};
use serde::Deserialize;
use serde_json::json;

use crate::{
    decode_utf8_prefix, read_bounded_line, RiskClass, Tool, ToolContext, ToolError, ToolOutput,
    MAX_LINE_BYTES, MAX_READ_BYTES, MAX_TOOL_OUTPUT_BYTES,
};

fn ensure_index(workspace: &Path) -> Result<IndexStore, ToolError> {
    let mut store = IndexStore::open_workspace(workspace).map_err(|e| ToolError::Execution {
        message: e.to_string(),
    })?;
    let stats = store.stats().map_err(|e| ToolError::Execution {
        message: e.to_string(),
    })?;
    if stats.files == 0 {
        index_workspace(
            workspace,
            &mut store,
            &IndexerConfig::default(),
            &IndexController::new(),
        )
        .map_err(|e| ToolError::Execution {
            message: format!("failed to build workspace index: {e}"),
        })?;
    }
    Ok(store)
}

/// `read_symbol` — read a single symbol definition by name (index + tree-sitter backed).
pub struct ReadSymbolTool;

#[derive(Deserialize)]
struct ReadSymbolArgs {
    path: String,
    symbol: String,
}

#[async_trait]
impl Tool for ReadSymbolTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read_symbol".to_string(),
            description: "Read a single symbol (function/class/struct/method) by name.".to_string(),
            parameters: json!({
                "type": "object",
                "required": ["path", "symbol"],
                "additionalProperties": false,
                "properties": {
                    "path": { "type": "string" },
                    "symbol": { "type": "string" }
                }
            }),
        }
    }

    fn risk(&self, _args: &serde_json::Value) -> RiskClass {
        RiskClass::ReadOnly
    }

    async fn run(
        &self,
        ctx: &ToolContext,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let parsed: ReadSymbolArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidArgs {
                message: e.to_string(),
            })?;
        let ctx = ctx.clone();
        let out = tokio::task::spawn_blocking(move || -> Result<String, ToolError> {
            let safe = ctx.resolve_safe(&parsed.path, Access::Read)?;
            let file = open_verified_read(&safe).map_err(|e| ToolError::Execution {
                message: e.to_string(),
            })?;
            let meta = file.metadata().map_err(|e| ToolError::Execution {
                message: format!("failed to stat '{}': {e}", parsed.path),
            })?;
            if meta.len() > MAX_READ_BYTES as u64 {
                return Err(ToolError::Execution {
                    message: format!(
                        "file '{}' exceeds {MAX_READ_BYTES} byte cap; use read_range instead",
                        parsed.path
                    ),
                });
            }
            let mut bytes = Vec::with_capacity(meta.len() as usize);
            file.take(MAX_READ_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| ToolError::Execution {
                    message: format!("failed to read '{}': {e}", parsed.path),
                })?;
            if bytes.len() > MAX_READ_BYTES {
                return Err(ToolError::Execution {
                    message: format!(
                        "file '{}' grew beyond {MAX_READ_BYTES} byte cap while reading; use read_range instead",
                        parsed.path
                    ),
                });
            }
            let content = String::from_utf8(bytes.clone()).map_err(|_| ToolError::Execution {
                message: format!("'{}' is not valid UTF-8 text", parsed.path),
            })?;
            let Some(lang) = LanguageId::from_path(safe.as_path()) else {
                return Err(ToolError::Execution {
                    message: format!(
                        "unsupported language for '{}'; use read_range instead",
                        parsed.path
                    ),
                });
            };
            let ex = extract_file(lang, &content).map_err(|e| ToolError::Execution {
                message: e.to_string(),
            })?;
            let matched: Vec<_> = ex
                .symbols
                .iter()
                .filter(|s| s.name == parsed.symbol)
                .collect();
            if matched.is_empty() {
                let names: Vec<_> = ex
                    .symbols
                    .iter()
                    .take(12)
                    .map(|s| s.name.as_str())
                    .collect();
                return Err(ToolError::Execution {
                    message: format!(
                        "symbol '{}' not found in '{}'. Available: {}",
                        parsed.symbol,
                        parsed.path,
                        if names.is_empty() {
                            "(none)".to_string()
                        } else {
                            names.join(", ")
                        }
                    ),
                });
            }
            let fp = FileFingerprint::from_bytes_and_meta(&bytes, Some(&meta));
            ctx.mark_read_safe(&safe, fp);
            let lines: Vec<&str> = content.lines().collect();
            let mut text = String::new();
            for sym in matched {
                let start = sym.start_line.max(1) as usize;
                let end = (sym.end_line as usize).min(lines.len());
                text.push_str(&format!(
                    "// {} ({}, lines {start}-{end})\n",
                    sym.name, sym.kind
                ));
                for i in start..=end {
                    if let Some(l) = lines.get(i - 1) {
                        text.push_str(&format!("{i:>4} | {l}\n"));
                    }
                }
                text.push('\n');
            }
            Ok(text)
        })
        .await
        .map_err(|e| ToolError::Execution {
            message: e.to_string(),
        })??;
        Ok(ToolOutput::text(out))
    }
}

/// `read_range` — read a specific 1-based line range from a file (streaming-safe cap).
pub struct ReadRangeTool;

#[derive(Deserialize)]
struct ReadRangeArgs {
    path: String,
    start_line: usize,
    end_line: usize,
}

#[async_trait]
impl Tool for ReadRangeTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read_range".to_string(),
            description: "Read a 1-based inclusive line range from a file.".to_string(),
            parameters: json!({
                "type": "object",
                "required": ["path", "start_line", "end_line"],
                "additionalProperties": false,
                "properties": {
                    "path": { "type": "string" },
                    "start_line": { "type": "integer", "minimum": 1 },
                    "end_line": { "type": "integer", "minimum": 1 }
                }
            }),
        }
    }

    fn risk(&self, _args: &serde_json::Value) -> RiskClass {
        RiskClass::ReadOnly
    }

    async fn run(
        &self,
        ctx: &ToolContext,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let parsed: ReadRangeArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidArgs {
                message: e.to_string(),
            })?;
        if parsed.start_line == 0 || parsed.end_line < parsed.start_line {
            return Err(ToolError::InvalidArgs {
                message: "start_line must be >= 1 and <= end_line".to_string(),
            });
        }
        let ctx = ctx.clone();
        let out = tokio::task::spawn_blocking(move || -> Result<String, ToolError> {
            let safe = ctx.resolve_safe(&parsed.path, Access::Read)?;
            let mut file = open_verified_read(&safe).map_err(|e| ToolError::Execution {
                message: e.to_string(),
            })?;
            let meta = file.metadata().map_err(|e| ToolError::Execution {
                message: format!("failed to stat '{}': {e}", parsed.path),
            })?;

            // Compute fingerprint directly from the opened file handle (bounded by MAX_READ_BYTES + 1)
            // instead of reopening by path (eliminates TOCTOU).
            let mut text = String::new();
            let mut line_buf = Vec::new();
            if meta.len() <= MAX_READ_BYTES as u64 {
                let mut bytes = Vec::with_capacity(meta.len() as usize);
                file.by_ref()
                    .take(MAX_READ_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|e| ToolError::Execution {
                        message: format!("failed to read '{}': {e}", parsed.path),
                    })?;
                if bytes.len() <= MAX_READ_BYTES {
                    let fp = FileFingerprint::from_bytes_and_meta(&bytes, Some(&meta));
                    ctx.mark_read_safe(&safe, fp);
                }
                let mut reader =
                    BufReader::with_capacity(16 * 1024, Cursor::new(bytes).chain(file));
                format_bounded_range(
                    &mut reader,
                    &parsed.path,
                    parsed.start_line,
                    parsed.end_line,
                    &mut line_buf,
                    &mut text,
                )?;
            } else {
                let mut reader = BufReader::with_capacity(16 * 1024, file);
                format_bounded_range(
                    &mut reader,
                    &parsed.path,
                    parsed.start_line,
                    parsed.end_line,
                    &mut line_buf,
                    &mut text,
                )?;
            }
            Ok(text)
        })
        .await
        .map_err(|e| ToolError::Execution {
            message: e.to_string(),
        })??;
        Ok(ToolOutput::text(out))
    }
}

fn format_bounded_range<R: std::io::BufRead>(
    reader: &mut R,
    path: &str,
    start_line: usize,
    end_line: usize,
    line_buf: &mut Vec<u8>,
    out: &mut String,
) -> Result<(), ToolError> {
    let mut line_no = 0usize;
    while let Some(truncated) =
        read_bounded_line(reader, MAX_LINE_BYTES, line_buf).map_err(|e| ToolError::Execution {
            message: format!("failed to read '{path}': {e}"),
        })?
    {
        line_no += 1;
        if line_no < start_line {
            continue;
        }
        if line_no > end_line || out.len() >= MAX_TOOL_OUTPUT_BYTES {
            break;
        }
        let line = if truncated {
            decode_utf8_prefix(line_buf)
        } else {
            std::str::from_utf8(line_buf)
        }
        .map_err(|_| ToolError::Execution {
            message: format!("'{path}' is not valid UTF-8 text"),
        })?;
        if truncated {
            out.push_str(&format!(
                "{line_no:>4} | {line} ... [line truncated at {MAX_LINE_BYTES} bytes]\n"
            ));
        } else {
            out.push_str(&format!("{line_no:>4} | {line}\n"));
        }
    }
    Ok(())
}

/// `search_symbols` — find symbols by exact or fuzzy name across the SQLite repo index.
pub struct SearchSymbolsTool;

#[derive(Deserialize)]
struct SearchSymbolsArgs {
    query: String,
    #[serde(default = "default_true")]
    fuzzy: bool,
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_true() -> bool {
    true
}

fn default_limit() -> usize {
    20
}

#[async_trait]
impl Tool for SearchSymbolsTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "search_symbols".to_string(),
            description: "Search indexed symbols by name (exact or fuzzy).".to_string(),
            parameters: json!({
                "type": "object",
                "required": ["query"],
                "additionalProperties": false,
                "properties": {
                    "query": { "type": "string" },
                    "fuzzy": { "type": "boolean" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                }
            }),
        }
    }

    fn risk(&self, _args: &serde_json::Value) -> RiskClass {
        RiskClass::ReadOnly
    }

    async fn run(
        &self,
        ctx: &ToolContext,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let parsed: SearchSymbolsArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidArgs {
                message: e.to_string(),
            })?;
        let ctx = ctx.clone();
        let hits = tokio::task::spawn_blocking(move || -> Result<Vec<String>, ToolError> {
            let store = ensure_index(&ctx.workspace)?;
            let raw_hits = store
                .find_symbol(&parsed.query, parsed.fuzzy, parsed.limit)
                .map_err(|e| ToolError::Execution {
                    message: e.to_string(),
                })?;
            // Never leak symbols from protected or out-of-workspace files.
            let lines = raw_hits
                .into_iter()
                .filter(|s| ctx.resolve_safe(&s.file_path, Access::Read).is_ok())
                .map(|s| {
                    format!(
                        "{}:{} [{}] {} — {}",
                        s.file_path, s.start_line, s.kind, s.name, s.signature
                    )
                })
                .collect();
            Ok(lines)
        })
        .await
        .map_err(|e| ToolError::Execution {
            message: e.to_string(),
        })??;
        if hits.is_empty() {
            return Ok(ToolOutput::text("No symbols matched.".to_string()));
        }
        Ok(ToolOutput::text(hits.join("\n")))
    }
}

/// `find_references` — index-based identifier reference search (LSP added in M11).
pub struct FindReferencesTool;

#[derive(Deserialize)]
struct FindReferencesArgs {
    symbol: String,
    #[serde(default = "default_ref_limit")]
    limit: usize,
}

fn default_ref_limit() -> usize {
    40
}

#[async_trait]
impl Tool for FindReferencesTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "find_references".to_string(),
            description: "Find references to a symbol across the repo index.".to_string(),
            parameters: json!({
                "type": "object",
                "required": ["symbol"],
                "additionalProperties": false,
                "properties": {
                    "symbol": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                }
            }),
        }
    }

    fn risk(&self, _args: &serde_json::Value) -> RiskClass {
        RiskClass::ReadOnly
    }

    async fn run(
        &self,
        ctx: &ToolContext,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let parsed: FindReferencesArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidArgs {
                message: e.to_string(),
            })?;
        let ctx = ctx.clone();
        let lines = tokio::task::spawn_blocking(move || -> Result<Vec<String>, ToolError> {
            let store = ensure_index(&ctx.workspace)?;
            let hits = store
                .find_references(&ctx.workspace, &parsed.symbol, parsed.limit)
                .map_err(|e| ToolError::Execution {
                    message: e.to_string(),
                })?;
            // Never leak references inside protected/secret files.
            Ok(hits
                .into_iter()
                .filter(|h| ctx.resolve_safe(&h.path, Access::Read).is_ok())
                .map(|h| format!("{}:{}: {}", h.path, h.line, h.text))
                .collect())
        })
        .await
        .map_err(|e| ToolError::Execution {
            message: e.to_string(),
        })??;
        if lines.is_empty() {
            return Ok(ToolOutput::text("No references found.".to_string()));
        }
        Ok(ToolOutput::text(lines.join("\n")))
    }
}

/// `structural_edit` — K4 Structural Edit Compiler tool with AST pre-flight syntax checking.
pub struct StructuralEditTool;

#[async_trait]
impl Tool for StructuralEditTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "structural_edit".to_string(),
            description:
                "Apply a structural AST edit intent (verified for syntax errors before write)."
                    .to_string(),
            parameters: edit_intent_json_schema(),
        }
    }

    fn risk(&self, _args: &serde_json::Value) -> RiskClass {
        RiskClass::Mutate
    }

    fn preview(&self, ctx: &ToolContext, args: &serde_json::Value) -> Option<String> {
        let intent: EditIntent = serde_json::from_value(args.clone()).ok()?;
        let compiled = compile_edit(&intent, ctx.guard(), None).ok()?;
        Some(compiled.unified_diff)
    }

    async fn run(
        &self,
        ctx: &ToolContext,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let intent: EditIntent =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidArgs {
                message: e.to_string(),
            })?;
        let ctx = ctx.clone();
        let (msg, diff) =
            tokio::task::spawn_blocking(move || -> Result<(String, String), ToolError> {
                let (safe, existed) = if let EditIntent::CreateFile { ref file, .. } = intent {
                    let s = ctx.resolve_safe(file, Access::Create)?;
                    let ex = s.as_path().exists();
                    (s, ex)
                } else {
                    (ctx.resolve_safe(intent.file(), Access::Write)?, true)
                };

                let expected_hash = if existed {
                    ctx.verify_unchanged_for_write(&safe)?;
                    let file = open_verified_read(&safe).map_err(|e| ToolError::Execution {
                        message: e.to_string(),
                    })?;
                    let mut raw_bytes = Vec::new();
                    file.take(MAX_PARSE_BYTES as u64 + 1)
                        .read_to_end(&mut raw_bytes)
                        .map_err(|e| ToolError::Execution {
                            message: format!("failed to read '{}': {e}", intent.file()),
                        })?;
                    if raw_bytes.len() > MAX_PARSE_BYTES {
                        return Err(ToolError::Execution {
                            message: format!(
                                "file '{}' exceeds {MAX_PARSE_BYTES} byte structural edit cap",
                                intent.file()
                            ),
                        });
                    }
                    // Re-verify recorded fingerprint after reading via `open_verified_read` and bind
                    // compilation to the exact BLAKE3 hash of those bytes.
                    ctx.verify_unchanged_for_write(&safe)?;
                    Some(*blake3::hash(&raw_bytes).as_bytes())
                } else {
                    Some(*blake3::hash(b"").as_bytes())
                };

                let compiled = compile_edit(&intent, ctx.guard(), expected_hash).map_err(|e| {
                    ToolError::Execution {
                        message: e.to_string(),
                    }
                })?;
                apply_edit(&compiled, ctx.guard()).map_err(|e| ToolError::Execution {
                    message: e.to_string(),
                })?;
                let access = if existed {
                    Access::Write
                } else {
                    Access::Create
                };
                if let Ok(safe_after) = ctx.resolve_safe(&compiled.rel_path, access) {
                    let fp = FileFingerprint::from_bytes_and_meta(
                        compiled.new_content.as_bytes(),
                        fs::metadata(safe_after.as_path()).ok().as_ref(),
                    );
                    if existed {
                        ctx.mark_read_safe(&safe_after, fp);
                    } else {
                        ctx.mark_created_safe(&safe_after, fp);
                    }
                }
                let message = format!(
                    "Applied {} to {}.\n{}",
                    intent.op_name(),
                    compiled.rel_path,
                    compiled.unified_diff
                );
                Ok((message, compiled.unified_diff))
            })
            .await
            .map_err(|e| ToolError::Execution {
                message: e.to_string(),
            })??;

        let mut out = ToolOutput::text(msg);
        out.preview = Some(diff);
        Ok(out)
    }
}

/// `verify` — K17 tiered verification tool (syntax/typecheck/lint/targeted/full tests).
pub struct VerifyTool;

#[derive(Deserialize)]
struct VerifyArgs {
    #[serde(default)]
    files: Vec<String>,
    #[serde(default = "default_verify_tier")]
    max_tier: u8,
}

fn default_verify_tier() -> u8 {
    4
}

#[async_trait]
impl Tool for VerifyTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "verify".to_string(),
            description:
                "Run K17 tiered verification (1=syntax, 2=typecheck, 3=lint, 4=targeted tests, 5=full tests)."
                    .to_string(),
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "files": { "type": "array", "items": { "type": "string" } },
                    "max_tier": { "type": "integer", "minimum": 1, "maximum": 5 }
                }
            }),
        }
    }

    fn risk(&self, _args: &serde_json::Value) -> RiskClass {
        RiskClass::Destructive
    }

    async fn run(
        &self,
        ctx: &ToolContext,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let parsed: VerifyArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidArgs {
                message: e.to_string(),
            })?;
        let mut validated_files = Vec::with_capacity(parsed.files.len());
        for f in &parsed.files {
            if f.starts_with('-') {
                return Err(ToolError::InvalidArgs {
                    message: format!("verify file path '{f}' cannot start with '-'"),
                });
            }
            let safe = ctx.resolve_safe(f, Access::Read)?;
            let rel = safe
                .as_path()
                .strip_prefix(&ctx.workspace)
                .unwrap_or(safe.as_path())
                .to_path_buf();
            validated_files.push(rel);
        }
        let table = ToolchainsTable::load_default().map_err(|e| ToolError::Execution {
            message: e.to_string(),
        })?;
        let vctx = VerifyCtx {
            workspace: ctx.workspace.clone(),
            changes: ChangeSet {
                files: validated_files,
            },
            timeout: Duration::from_secs(120),
            overrides: Default::default(),
        };
        let report = run_tiered_verify(&vctx, &table, parsed.max_tier.clamp(1, 5))
            .await
            .map_err(|e| ToolError::Execution {
                message: e.to_string(),
            })?;
        Ok(ToolOutput::text(report.format_for_agent()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolRegistry;
    use tempfile::TempDir;

    #[tokio::test]
    async fn index_tools_and_structural_edit_work_end_to_end() {
        let tmp = TempDir::new().expect("tempdir");
        fs::write(
            tmp.path().join("lib.rs"),
            "pub fn greet(name: &str) -> String {\n    format!(\"hi {name}\")\n}\n",
        )
        .expect("write");
        let ctx = ToolContext::new(tmp.path().to_path_buf()).expect("ctx");
        let reg = ToolRegistry::with_builtins();

        // read_symbol marks file as read
        let sym_out = reg
            .get("read_symbol")
            .expect("tool")
            .run(&ctx, json!({"path": "lib.rs", "symbol": "greet"}))
            .await
            .expect("read_symbol");
        assert!(sym_out.content.contains("greet"));

        // read_range works
        let range_out = reg
            .get("read_range")
            .expect("tool")
            .run(
                &ctx,
                json!({"path": "lib.rs", "start_line": 1, "end_line": 2}),
            )
            .await
            .expect("read_range");
        assert!(range_out.content.contains("pub fn greet"));

        // search_symbols finds greet fuzzily
        let search_out = reg
            .get("search_symbols")
            .expect("tool")
            .run(&ctx, json!({"query": "gret", "fuzzy": true}))
            .await
            .expect("search_symbols");
        assert!(search_out.content.contains("greet"));

        // find_references locates occurrences
        let ref_out = reg
            .get("find_references")
            .expect("tool")
            .run(&ctx, json!({"symbol": "greet"}))
            .await
            .expect("find_references");
        assert!(ref_out.content.contains("lib.rs:1"));

        // structural_edit replaces body cleanly
        let edit_out = reg
            .get("structural_edit")
            .expect("tool")
            .run(
                &ctx,
                json!({
                    "op": "replace_symbol_body",
                    "file": "lib.rs",
                    "symbol": "greet",
                    "new_body": "format!(\"hello {name}\")"
                }),
            )
            .await
            .expect("structural_edit");
        assert!(edit_out.content.contains("hello"));
        assert!(fs::read_to_string(tmp.path().join("lib.rs"))
            .expect("read")
            .contains("hello {name}"));

        // verify rejects leading '-' and outside-workspace paths, and has Destructive risk
        let verify_tool = reg.get("verify").expect("verify");
        assert_eq!(verify_tool.risk(&json!({})), RiskClass::Destructive);
        assert!(verify_tool
            .run(&ctx, json!({"files": ["--help"]}))
            .await
            .is_err());
        assert!(verify_tool
            .run(&ctx, json!({"files": ["../outside.rs"]}))
            .await
            .is_err());
    }
}
