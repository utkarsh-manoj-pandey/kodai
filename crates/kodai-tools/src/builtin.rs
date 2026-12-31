//! M01 built-in tools: `list_dir`, `read_file`, `search`, `edit`, `write_file`, `finish`.

use std::fs;
use std::io::{BufReader, Read};

use async_trait::async_trait;
use ignore::WalkBuilder;
use kodai_edit::whitespace::{detect_line_ending, LineEnding};
use kodai_providers::ToolSpec;
use kodai_safety::{atomic_write, open_verified_read, Access, FileFingerprint};
use regex::RegexBuilder;
use serde::Deserialize;
use serde_json::json;
use similar::TextDiff;

use crate::{
    decode_utf8_prefix, read_bounded_line, RiskClass, Tool, ToolContext, ToolError, ToolOutput,
    MAX_LINE_BYTES, MAX_LIST_ENTRIES, MAX_READ_BYTES, MAX_SEARCH_RESULTS, MAX_TOOL_OUTPUT_BYTES,
    MAX_WRITE_BYTES,
};

/// `list_dir` — list files and subdirectories (gitignore-aware).
pub struct ListDirTool;

#[derive(Deserialize)]
struct ListDirArgs {
    #[serde(default = "default_dot")]
    path: String,
    #[serde(default = "default_depth")]
    max_depth: usize,
}

fn default_dot() -> String {
    ".".to_string()
}

fn default_depth() -> usize {
    2
}

#[async_trait]
impl Tool for ListDirTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "list_dir".to_string(),
            description: "List directory entries (gitignore-aware).".to_string(),
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "path": { "type": "string" },
                    "max_depth": { "type": "integer", "minimum": 1, "maximum": 5 }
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
        let parsed: ListDirArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidArgs {
                message: e.to_string(),
            })?;
        let ctx = ctx.clone();
        let out = tokio::task::spawn_blocking(move || -> Result<String, ToolError> {
            let target = if parsed.path == "." {
                ctx.workspace.clone()
            } else {
                ctx.resolve_existing_path(&parsed.path)?
            };
            if !target.is_dir() {
                return Err(ToolError::Execution {
                    message: format!("'{}' is not a directory", parsed.path),
                });
            }

            let depth = parsed.max_depth.clamp(1, 5);
            let mut entries = Vec::new();
            let mut capped = false;
            let walker = WalkBuilder::new(&target)
                .max_depth(Some(depth))
                .hidden(false)
                .sort_by_file_name(|a, b| a.cmp(b))
                .filter_entry(|e| e.file_name() != ".git")
                .build();

            for entry in walker.flatten() {
                if entry.path() == target {
                    continue;
                }
                let rel = entry
                    .path()
                    .strip_prefix(&ctx.workspace)
                    .unwrap_or(entry.path());
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                // Hide protected paths (files, directories, and escaping symlinks) from listings.
                if ctx.resolve_safe(&rel_str, Access::Read).is_err() {
                    continue;
                }
                if entries.len() >= MAX_LIST_ENTRIES {
                    capped = true;
                    break;
                }
                let suffix = if entry.file_type().is_some_and(|ft| ft.is_dir()) {
                    "/"
                } else {
                    ""
                };
                entries.push(format!("{}{suffix}", rel.display()));
            }
            entries.sort();
            if capped {
                entries.push(format!("... (capped at {MAX_LIST_ENTRIES} entries)"));
            }
            Ok(entries.join("\n"))
        })
        .await
        .map_err(|e| ToolError::Execution {
            message: e.to_string(),
        })??;
        Ok(ToolOutput::text(out))
    }
}

/// `read_file` — read a file (optionally a line range) with size cap.
pub struct ReadFileTool;

#[derive(Deserialize)]
struct ReadFileArgs {
    path: String,
    start_line: Option<usize>,
    end_line: Option<usize>,
}

#[async_trait]
impl Tool for ReadFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read_file".to_string(),
            description: "Read a file (optionally a 1-based line range).".to_string(),
            parameters: json!({
                "type": "object",
                "required": ["path"],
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
        let parsed: ReadFileArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidArgs {
                message: e.to_string(),
            })?;
        if parsed.start_line == Some(0) {
            return Err(ToolError::InvalidArgs {
                message: "start_line must be >= 1".to_string(),
            });
        }
        if let (Some(s), Some(e)) = (parsed.start_line, parsed.end_line) {
            if s > e {
                return Err(ToolError::InvalidArgs {
                    message: format!("start_line ({s}) > end_line ({e})"),
                });
            }
        }

        let safe = ctx.resolve_safe(&parsed.path, Access::Read)?;
        let file = open_verified_read(&safe).map_err(|e| ToolError::Execution {
            message: e.to_string(),
        })?;
        let meta = file.metadata().map_err(|e| ToolError::Execution {
            message: format!("failed to stat '{}': {e}", parsed.path),
        })?;

        // Whole-file read enforces MAX_READ_BYTES; line-range reads stream with bounded lines so
        // multi-GB or minified single-line files cannot OOM.
        if meta.len() > MAX_READ_BYTES as u64 {
            if parsed.start_line.is_none() {
                return Err(ToolError::Execution {
                    message: format!(
                        "file '{}' is {} bytes (exceeds {MAX_READ_BYTES} byte cap); pass start_line and end_line",
                        parsed.path,
                        meta.len()
                    ),
                });
            }
            let start = parsed.start_line.unwrap_or(1).max(1);
            let end = parsed.end_line.unwrap_or(start.saturating_add(400));
            let mut reader = BufReader::with_capacity(16 * 1024, file);
            let mut line_buf = Vec::new();
            let mut line_no = 0usize;
            let mut out = String::new();
            while let Some(truncated) =
                read_bounded_line(&mut reader, MAX_LINE_BYTES, &mut line_buf).map_err(|e| {
                    ToolError::Execution {
                        message: format!("failed to read '{}': {e}", parsed.path),
                    }
                })?
            {
                line_no += 1;
                if line_no < start {
                    continue;
                }
                if line_no > end || out.len() >= MAX_TOOL_OUTPUT_BYTES {
                    break;
                }
                let line = if truncated {
                    decode_utf8_prefix(&line_buf)
                } else {
                    std::str::from_utf8(&line_buf)
                }
                .map_err(|_| ToolError::Execution {
                    message: format!("'{}' is not valid UTF-8 text (binary file?)", parsed.path),
                })?;
                if truncated {
                    out.push_str(&format!(
                        "{line_no:>4} | {line} ... [line truncated at {MAX_LINE_BYTES} bytes]\n"
                    ));
                } else {
                    out.push_str(&format!("{line_no:>4} | {line}\n"));
                }
            }
            return Ok(ToolOutput::text(out));
        }

        let mut bytes = Vec::with_capacity(meta.len().min(MAX_READ_BYTES as u64) as usize);
        file.take(MAX_READ_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| ToolError::Execution {
                message: format!("failed to read '{}': {e}", parsed.path),
            })?;
        if bytes.len() > MAX_READ_BYTES {
            return Err(ToolError::Execution {
                message: format!(
                    "file '{}' grew beyond {MAX_READ_BYTES} byte cap while reading; pass start_line and end_line",
                    parsed.path
                ),
            });
        }
        let text = String::from_utf8(bytes.clone()).map_err(|_| ToolError::Execution {
            message: format!("'{}' is not valid UTF-8 text (binary file?)", parsed.path),
        })?;

        let fp = FileFingerprint::from_bytes_and_meta(&bytes, Some(&meta));
        ctx.mark_read_safe(&safe, fp);

        let lines: Vec<&str> = text.lines().collect();
        let start = parsed.start_line.unwrap_or(1).max(1);
        let end = parsed.end_line.unwrap_or(lines.len()).min(lines.len());
        if start > end && !lines.is_empty() {
            return Err(ToolError::InvalidArgs {
                message: format!("start_line ({start}) > end_line ({end})"),
            });
        }

        let mut out = String::new();
        for idx in start..=end {
            if let Some(line) = lines.get(idx - 1) {
                out.push_str(&format!("{idx:>4} | {line}\n"));
            }
        }
        Ok(ToolOutput::text(out))
    }
}

/// `search` — gitignore-aware regex/literal search across workspace files.
pub struct SearchTool;

#[derive(Deserialize)]
struct SearchArgs {
    query: String,
    glob: Option<String>,
    max_results: Option<usize>,
}

#[async_trait]
impl Tool for SearchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "search".to_string(),
            description: "Search text in the project (regex or literal, gitignore-aware)."
                .to_string(),
            parameters: json!({
                "type": "object",
                "required": ["query"],
                "additionalProperties": false,
                "properties": {
                    "query": { "type": "string" },
                    "glob": { "type": "string" },
                    "max_results": { "type": "integer", "minimum": 1, "maximum": 100 }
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
        let parsed: SearchArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidArgs {
                message: e.to_string(),
            })?;
        let re = RegexBuilder::new(&parsed.query)
            .size_limit(1024 * 1024)
            .build()
            .map_err(|e| ToolError::InvalidArgs {
                message: format!("invalid regex '{}': {e}", parsed.query),
            })?;
        let limit = parsed
            .max_results
            .unwrap_or(MAX_SEARCH_RESULTS)
            .clamp(1, MAX_SEARCH_RESULTS);

        let overrides = if let Some(glob_pat) = &parsed.glob {
            let mut ob = ignore::overrides::OverrideBuilder::new(&ctx.workspace);
            ob.add(glob_pat).map_err(|e| ToolError::InvalidArgs {
                message: format!("invalid glob '{glob_pat}': {e}"),
            })?;
            Some(ob.build().map_err(|e| ToolError::InvalidArgs {
                message: format!("invalid glob '{glob_pat}': {e}"),
            })?)
        } else {
            None
        };

        let ctx = ctx.clone();
        let matches = tokio::task::spawn_blocking(move || {
            let mut builder = WalkBuilder::new(&ctx.workspace);
            builder
                .hidden(false)
                .sort_by_file_name(|a, b| a.cmp(b))
                .filter_entry(|e| {
                    let n = e.file_name().to_str();
                    !matches!(
                        n,
                        Some(
                            ".git"
                                | ".kodai"
                                | "target"
                                | "node_modules"
                                | ".venv"
                                | "venv"
                                | "dist"
                                | "build"
                                | "__pycache__"
                        )
                    )
                });
            if let Some(ov) = overrides {
                builder.overrides(ov);
            }

            let mut hits = Vec::new();
            let mut buf = Vec::new();
            'walk: for entry in builder.build().flatten() {
                if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                if meta.len() > MAX_READ_BYTES as u64 {
                    continue;
                }
                let rel = entry
                    .path()
                    .strip_prefix(&ctx.workspace)
                    .unwrap_or(entry.path());
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                // Enforce ProtectedPaths so `search` can never leak `.env` / private keys.
                let Ok(safe) = ctx.resolve_safe(&rel_str, Access::Read) else {
                    continue;
                };
                let Ok(file) = open_verified_read(&safe) else {
                    continue;
                };
                buf.clear();
                if file
                    .take(MAX_READ_BYTES as u64 + 1)
                    .read_to_end(&mut buf)
                    .is_err()
                {
                    continue;
                }
                if buf.len() > MAX_READ_BYTES {
                    continue;
                }
                let Ok(content) = std::str::from_utf8(&buf) else {
                    continue;
                };
                for (idx, line) in content.lines().enumerate() {
                    if re.is_match(line) {
                        hits.push(format!("{}:{}: {}", rel.display(), idx + 1, line.trim()));
                        if hits.len() >= limit {
                            break 'walk;
                        }
                    }
                }
            }
            hits
        })
        .await
        .map_err(|e| ToolError::Execution {
            message: e.to_string(),
        })?;

        if matches.is_empty() {
            Ok(ToolOutput::text("No matches found.".to_string()))
        } else {
            Ok(ToolOutput::text(matches.join("\n")))
        }
    }
}

/// `edit` — search/replace edit with exact -> whitespace-tolerant matching and CRLF preservation.
pub struct EditTool;

#[derive(Deserialize)]
struct EditArgs {
    path: String,
    search: String,
    replace: String,
}

impl EditTool {
    fn compute_replacement(
        original: &str,
        search: &str,
        replace: &str,
    ) -> Result<String, ToolError> {
        if search.trim().is_empty() {
            return Err(ToolError::InvalidArgs {
                message: "'search' cannot be empty or whitespace-only".to_string(),
            });
        }

        // Normalize CRLF -> LF for matching, preserve dominant original line ending on output.
        let is_crlf = detect_line_ending(original) == LineEnding::Crlf;
        let norm_orig = original.replace("\r\n", "\n");
        let norm_search = search.replace("\r\n", "\n");
        let norm_replace = replace.replace("\r\n", "\n");

        // 1. Exact match
        let exact_matches: Vec<(usize, &str)> = norm_orig.match_indices(&norm_search).collect();
        let replaced_lf = if exact_matches.len() == 1 {
            norm_orig.replacen(&norm_search, &norm_replace, 1)
        } else if exact_matches.len() > 1 {
            return Err(ToolError::Execution {
                message: format!(
                    "found {} exact matches for `search` block; include more surrounding context to make it unique",
                    exact_matches.len()
                ),
            });
        } else {
            // 2. Whitespace-tolerant line-trimmed match
            whitespace_tolerant_replace(&norm_orig, &norm_search, &norm_replace)?
        };

        if is_crlf {
            Ok(replaced_lf.replace('\n', "\r\n"))
        } else {
            Ok(replaced_lf)
        }
    }
}

fn whitespace_tolerant_replace(
    norm_orig: &str,
    norm_search: &str,
    norm_replace: &str,
) -> Result<String, ToolError> {
    let orig_lines: Vec<&str> = norm_orig.split('\n').collect();
    let search_lines: Vec<&str> = norm_search.split('\n').collect();
    if search_lines.is_empty() || orig_lines.len() < search_lines.len() {
        return Err(ToolError::Execution {
            message: "search block did not match any lines in file".to_string(),
        });
    }

    let mut matched_starts = Vec::new();
    for i in 0..=orig_lines.len() - search_lines.len() {
        let all_match = search_lines
            .iter()
            .enumerate()
            .all(|(j, s)| orig_lines[i + j].trim() == s.trim());
        if all_match {
            matched_starts.push(i);
        }
    }

    match matched_starts.as_slice() {
        [] => Err(ToolError::Execution {
            message: "search block did not match any text (tried exact and whitespace-tolerant matching); re-read the file and verify exact lines".to_string(),
        }),
        [start] => {
            let mut out_lines: Vec<&str> = Vec::with_capacity(orig_lines.len());
            out_lines.extend_from_slice(&orig_lines[..*start]);
            let rep_lines: Vec<&str> = norm_replace.split('\n').collect();
            out_lines.extend(rep_lines);
            out_lines.extend_from_slice(&orig_lines[*start + search_lines.len()..]);
            Ok(out_lines.join("\n"))
        }
        many => Err(ToolError::Execution {
            message: format!(
                "whitespace-tolerant search matched {} locations; include more surrounding lines",
                many.len()
            ),
        }),
    }
}

#[async_trait]
impl Tool for EditTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "edit".to_string(),
            description:
                "Replace a unique text block in an existing file (requires read_file first)."
                    .to_string(),
            parameters: json!({
                "type": "object",
                "required": ["path", "search", "replace"],
                "additionalProperties": false,
                "properties": {
                    "path": { "type": "string" },
                    "search": { "type": "string" },
                    "replace": { "type": "string" }
                }
            }),
        }
    }

    fn risk(&self, _args: &serde_json::Value) -> RiskClass {
        RiskClass::Mutate
    }

    fn preview(&self, ctx: &ToolContext, args: &serde_json::Value) -> Option<String> {
        let parsed: EditArgs = serde_json::from_value(args.clone()).ok()?;
        let safe = ctx.resolve_safe(&parsed.path, Access::Read).ok()?;
        let file = open_verified_read(&safe).ok()?;
        let mut raw_bytes = Vec::new();
        file.take(MAX_READ_BYTES as u64 + 1)
            .read_to_end(&mut raw_bytes)
            .ok()?;
        if raw_bytes.len() > MAX_READ_BYTES {
            return None;
        }
        let original = String::from_utf8(raw_bytes).ok()?;
        let updated = Self::compute_replacement(&original, &parsed.search, &parsed.replace).ok()?;
        let diff = TextDiff::from_lines(&original, &updated)
            .unified_diff()
            .header(&parsed.path, &parsed.path)
            .to_string();
        Some(diff)
    }

    async fn run(
        &self,
        ctx: &ToolContext,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let parsed: EditArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidArgs {
                message: e.to_string(),
            })?;
        let safe = ctx.resolve_safe(&parsed.path, Access::Write)?;
        ctx.verify_unchanged_for_write(&safe)?;
        let file = open_verified_read(&safe).map_err(|e| ToolError::Execution {
            message: e.to_string(),
        })?;
        let mut raw_bytes = Vec::new();
        file.take(MAX_READ_BYTES as u64 + 1)
            .read_to_end(&mut raw_bytes)
            .map_err(|e| ToolError::Execution {
                message: format!("failed to read '{}': {e}", parsed.path),
            })?;
        if raw_bytes.len() > MAX_READ_BYTES {
            return Err(ToolError::Execution {
                message: format!(
                    "file '{}' exceeds {MAX_READ_BYTES} byte cap; refusing to truncate and write",
                    parsed.path
                ),
            });
        }
        let original = String::from_utf8(raw_bytes).map_err(|_| ToolError::Execution {
            message: format!("'{}' is not valid UTF-8 text", parsed.path),
        })?;
        let updated = Self::compute_replacement(&original, &parsed.search, &parsed.replace)?;
        atomic_write(&safe, updated.as_bytes()).map_err(|e| ToolError::Execution {
            message: e.to_string(),
        })?;
        let new_fp = FileFingerprint::from_bytes_and_meta(
            updated.as_bytes(),
            fs::metadata(safe.as_path()).ok().as_ref(),
        );
        ctx.mark_read_safe(&safe, new_fp);

        let diff = TextDiff::from_lines(&original, &updated)
            .unified_diff()
            .header(&parsed.path, &parsed.path)
            .to_string();
        let mut out = ToolOutput::text(format!("Edited {}.\n{diff}", parsed.path));
        out.preview = Some(diff);
        Ok(out)
    }
}

/// `write_file` — create or overwrite a file inside the workspace.
pub struct WriteFileTool;

#[derive(Deserialize)]
struct WriteFileArgs {
    path: String,
    content: String,
}

#[async_trait]
impl Tool for WriteFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "write_file".to_string(),
            description: "Create or overwrite a file in the workspace.".to_string(),
            parameters: json!({
                "type": "object",
                "required": ["path", "content"],
                "additionalProperties": false,
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                }
            }),
        }
    }

    fn risk(&self, _args: &serde_json::Value) -> RiskClass {
        RiskClass::Mutate
    }

    fn preview(&self, _ctx: &ToolContext, args: &serde_json::Value) -> Option<String> {
        let parsed: WriteFileArgs = serde_json::from_value(args.clone()).ok()?;
        Some(format!(
            "write {} ({} bytes)",
            parsed.path,
            parsed.content.len()
        ))
    }

    async fn run(
        &self,
        ctx: &ToolContext,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let parsed: WriteFileArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidArgs {
                message: e.to_string(),
            })?;
        if parsed.content.len() > MAX_WRITE_BYTES {
            return Err(ToolError::Execution {
                message: format!(
                    "content size ({} bytes) exceeds maximum allowed write size ({MAX_WRITE_BYTES} bytes)",
                    parsed.content.len()
                ),
            });
        }
        let safe = ctx.resolve_safe(&parsed.path, Access::Create)?;
        let existed = safe.as_path().exists();
        if existed {
            // Overwriting an existing file requires read-before-write + unchanged check.
            ctx.verify_unchanged_for_write(&safe)?;
        }
        atomic_write(&safe, parsed.content.as_bytes()).map_err(|e| ToolError::Execution {
            message: e.to_string(),
        })?;
        let fp = FileFingerprint::from_bytes_and_meta(
            parsed.content.as_bytes(),
            fs::metadata(safe.as_path()).ok().as_ref(),
        );
        if existed {
            ctx.mark_read_safe(&safe, fp);
        } else {
            ctx.mark_created_safe(&safe, fp);
        }
        Ok(ToolOutput::text(format!(
            "Wrote {} ({} bytes).",
            parsed.path,
            parsed.content.len()
        )))
    }
}

/// `finish` — declare the task complete with a summary.
pub struct FinishTool;

#[derive(Deserialize)]
struct FinishArgs {
    summary: String,
    #[serde(default)]
    caveats: Vec<String>,
}

#[async_trait]
impl Tool for FinishTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "finish".to_string(),
            description: "Declare the task complete with a summary.".to_string(),
            parameters: json!({
                "type": "object",
                "required": ["summary"],
                "additionalProperties": false,
                "properties": {
                    "summary": { "type": "string" },
                    "caveats": { "type": "array", "items": { "type": "string" } }
                }
            }),
        }
    }

    fn risk(&self, _args: &serde_json::Value) -> RiskClass {
        RiskClass::ReadOnly
    }

    async fn run(
        &self,
        _ctx: &ToolContext,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let parsed: FinishArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidArgs {
                message: e.to_string(),
            })?;
        let mut msg = parsed.summary;
        if !parsed.caveats.is_empty() {
            msg.push_str("\nCaveats:\n");
            for c in parsed.caveats {
                msg.push_str(&format!("- {c}\n"));
            }
        }
        let mut out = ToolOutput::text(msg);
        out.is_finish = true;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cap_output_smart, ToolRegistry};
    use tempfile::TempDir;

    #[tokio::test]
    async fn edit_supports_whitespace_tolerance_crlf_and_rejects_ambiguous() {
        let tmp = TempDir::new().expect("tempdir");
        let file_path = tmp.path().join("sample.rs");
        fs::write(&file_path, "fn main() {\r\n    let x = 1;\r\n}\r\n").expect("write");

        let ctx = ToolContext::new(tmp.path().to_path_buf()).expect("ctx");
        let edit = EditTool;

        // Must fail before read_file
        let err = edit
            .run(
                &ctx,
                json!({"path": "sample.rs", "search": "let x = 1;", "replace": "let x = 2;"}),
            )
            .await
            .expect_err("read-before-write must block");
        assert!(matches!(err, ToolError::ReadBeforeWrite { .. }));

        // Read first
        ReadFileTool
            .run(&ctx, json!({"path": "sample.rs"}))
            .await
            .expect("read");

        // Whitespace-tolerant multi-line edit preserves CRLF
        edit.run(
            &ctx,
            json!({
                "path": "sample.rs",
                "search": "fn main() {\nlet x = 1;\n}",
                "replace": "fn main() {\n    let x = 42;\n}"
            }),
        )
        .await
        .expect("edit");

        let updated = fs::read_to_string(&file_path).expect("read back");
        assert_eq!(updated, "fn main() {\r\n    let x = 42;\r\n}\r\n");

        // Whitespace-only search rejected
        let ws_err = edit
            .run(
                &ctx,
                json!({"path": "sample.rs", "search": "   \n  ", "replace": "y"}),
            )
            .await
            .expect_err("whitespace-only search must fail");
        assert!(matches!(ws_err, ToolError::InvalidArgs { .. }));

        // No-match error
        let no_match = edit
            .run(
                &ctx,
                json!({"path": "sample.rs", "search": "nonexistent", "replace": "y"}),
            )
            .await
            .expect_err("no match");
        assert!(no_match.to_string().contains("did not match"));

        // Multiple-match error (re-read after external edit so read-before-write passes)
        fs::write(&file_path, "dup\ndup\n").expect("write dup");
        let stale = edit
            .run(
                &ctx,
                json!({"path": "sample.rs", "search": "dup", "replace": "one"}),
            )
            .await
            .expect_err("external change must be rejected");
        assert!(stale.to_string().contains("External change"));

        ReadFileTool
            .run(&ctx, json!({"path": "sample.rs"}))
            .await
            .expect("re-read");
        let multi = edit
            .run(
                &ctx,
                json!({"path": "sample.rs", "search": "dup", "replace": "one"}),
            )
            .await
            .expect_err("multi match");
        assert!(multi.to_string().contains("2 exact matches"));
    }

    #[tokio::test]
    async fn oversized_edit_and_write_are_rejected() {
        let tmp = TempDir::new().expect("tempdir");
        let big_path = tmp.path().join("big.txt");
        let big_content = "a".repeat(MAX_READ_BYTES + 10);
        fs::write(&big_path, &big_content).expect("write big");
        let ctx = ToolContext::new(tmp.path().to_path_buf()).expect("ctx");
        let safe = ctx.resolve_safe("big.txt", Access::Read).expect("safe");
        ctx.mark_read_safe(
            &safe,
            FileFingerprint::from_bytes_and_meta(big_content.as_bytes(), None),
        );
        let err = EditTool
            .run(
                &ctx,
                json!({"path": "big.txt", "search": "aaa", "replace": "bbb"}),
            )
            .await
            .expect_err("must reject oversized edit");
        assert!(err.to_string().contains("cap"));

        let w_err = WriteFileTool
            .run(
                &ctx,
                json!({"path": "huge.txt", "content": "x".repeat(MAX_WRITE_BYTES + 1)}),
            )
            .await
            .expect_err("must reject oversized write");
        assert!(w_err
            .to_string()
            .contains("exceeds maximum allowed write size"));
    }

    #[tokio::test]
    async fn protected_secret_files_and_config_are_blocked_across_tools() {
        let tmp = TempDir::new().expect("tempdir");
        fs::write(tmp.path().join(".env"), "OPENAI_API_KEY=sk-secret\n").expect("env");
        fs::write(tmp.path().join("kodai.toml"), "[general]\nmode = \"ask\"\n").expect("toml");
        fs::write(tmp.path().join("ok.txt"), "hello world\n").expect("ok");

        let ctx = ToolContext::new(tmp.path().to_path_buf()).expect("ctx");

        assert!(ReadFileTool
            .run(&ctx, json!({"path": ".env"}))
            .await
            .is_err());
        assert!(WriteFileTool
            .run(
                &ctx,
                json!({"path": "kodai.toml", "content": "[general]\nmode = \"auto\"\n"})
            )
            .await
            .is_err());
        let search_out = SearchTool
            .run(&ctx, json!({"query": "OPENAI_API_KEY"}))
            .await
            .expect("search");
        assert!(!search_out.content.contains("sk-secret"));
    }

    #[test]
    fn cap_output_smart_and_validate_args_enforce_bounds() {
        let text = (0..200)
            .map(|i| format!("line {i} some text here"))
            .collect::<Vec<_>>()
            .join("\n");
        let (capped, was_trunc) = cap_output_smart(&text, 300);
        assert!(was_trunc);
        assert!(capped.len() <= 300);

        let (tiny, _) = cap_output_smart(&text, 20);
        assert!(tiny.len() <= 20);

        let spec = ToolRegistry::with_builtins()
            .get("structural_edit")
            .expect("structural_edit")
            .spec();
        assert!(ToolRegistry::validate_args(
            &spec,
            &json!({"op": "delete_symbol", "file": "a.rs", "symbol": "f"})
        )
        .is_ok());
        assert!(ToolRegistry::validate_args(
            &spec,
            &json!({"op": "delete_symbol", "file": "a.rs"})
        )
        .is_err());
    }

    #[test]
    fn path_escape_is_blocked() {
        let tmp = TempDir::new().expect("tempdir");
        let ctx = ToolContext::new(tmp.path().to_path_buf()).expect("ctx");
        let err = ctx
            .resolve_write_path("../outside.txt")
            .expect_err("escape");
        assert!(matches!(err, ToolError::PathEscape { .. }));
    }
}
