//! Core K4 compiler: resolve safe path -> splice -> pre-flight tree-sitter re-parse -> diff hunks.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;

use kodai_index::{extract_file, levenshtein, ExtractedSymbol, LanguageId};
use kodai_safety::{open_verified_read, resolve, Access, SafePath, Workspace};
use serde::{Deserialize, Serialize};
use similar::{ChangeTag, TextDiff};
use tree_sitter::Node;

use crate::error::{EditError, SymbolCandidate};
use crate::intent::EditIntent;
use crate::whitespace::{
    detect_indent_unit, detect_line_ending, leading_indent, normalize_to_lf, rebase_indent,
    restore_line_ending, search_replace_lf, MatchKind,
};

/// Maximum file size eligible for full tree-sitter AST re-parse (1 MiB).
pub const MAX_PARSE_BYTES: usize = 1_048_576;
/// Maximum file size eligible for non-AST edits (`SearchReplace`, `ReplaceLines`, `CreateFile`).
const MAX_EDIT_BYTES: usize = 4 * 1024 * 1024;
/// Cap on collected syntax error nodes to bound memory while catching multi-error edits.
const MAX_SYNTAX_ERRORS: usize = 1_024;

/// One unified diff hunk emitted by [`compile`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hunk {
    /// 1-indexed start line in original text.
    pub old_start: usize,
    /// Line count in original text.
    pub old_lines: usize,
    /// 1-indexed start line in updated text.
    pub new_start: usize,
    /// Line count in updated text.
    pub new_lines: usize,
    /// Unified diff lines (` `, `-`, `+` prefixed).
    pub lines: Vec<String>,
}

/// Successfully compiled, syntax-verified edit ready for preview or atomic write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledEdit {
    /// Canonical absolute target path inside the workspace.
    pub file: PathBuf,
    /// Workspace-relative path string.
    pub rel_path: String,
    /// BLAKE3 hash of original bytes (hash of empty slice for `CreateFile` when missing).
    pub before_hash: [u8; 32],
    /// Complete updated file text (preserving CRLF/LF and trailing newline).
    pub new_content: String,
    /// Unified diff hunks computed via `similar`.
    pub hunks: Vec<Hunk>,
    /// Full unified diff text suitable for approval previews.
    pub unified_diff: String,
    /// Which match tier was used for `SearchReplace` fallback.
    pub match_kind: Option<MatchKind>,
}

fn read_bounded_bytes(safe: &SafePath, rel: &str, max_bytes: usize) -> Result<Vec<u8>, EditError> {
    let file = open_verified_read(safe)?;
    let mut bytes = Vec::new();
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| EditError::Io {
            path: rel.to_string(),
            source,
        })?;
    if bytes.len() > max_bytes {
        return Err(EditError::InvalidIntent {
            message: format!("'{rel}' exceeds maximum edit read size ({max_bytes} bytes)"),
        });
    }
    Ok(bytes)
}

/// Compile an [`EditIntent`] against `ws` without modifying disk.
///
/// If `expected_before_hash` is `Some(hash)`, rejects the edit when the file on disk has changed.
pub fn compile(
    intent: &EditIntent,
    ws: &Workspace,
    expected_before_hash: Option<[u8; 32]>,
) -> Result<CompiledEdit, EditError> {
    let rel = intent.file();
    if let EditIntent::CreateFile { content, .. } = intent {
        if content.len() > MAX_EDIT_BYTES {
            return Err(EditError::InvalidIntent {
                message: format!(
                    "content for '{rel}' ({} bytes) exceeds maximum edit size ({MAX_EDIT_BYTES} bytes)",
                    content.len()
                ),
            });
        }
        let safe = resolve(ws, rel, Access::Create)?;
        let before = if safe.as_path().exists() {
            let raw = read_bounded_bytes(&safe, rel, MAX_EDIT_BYTES)?;
            String::from_utf8(raw).map_err(|_| EditError::InvalidIntent {
                message: format!(
                    "existing file '{rel}' is not valid UTF-8 text; refusing to overwrite blindly"
                ),
            })?
        } else {
            String::new()
        };
        let before_hash = *blake3::hash(before.as_bytes()).as_bytes();
        if let Some(exp) = expected_before_hash {
            if exp != before_hash {
                return Err(EditError::StaleHash {
                    path: rel.to_string(),
                });
            }
        }
        let lang = LanguageId::from_path(safe.as_path());
        if let Some(l) = lang {
            if l.is_grammar_compiled() && content.len() <= MAX_PARSE_BYTES {
                let norm_new = normalize_to_lf(content);
                verify_no_new_syntax_errors(rel, l, "", &norm_new)?;
            }
        }
        let (hunks, unified_diff) = build_diff(rel, &before, content);
        return Ok(CompiledEdit {
            file: safe.as_path().to_path_buf(),
            rel_path: rel.to_string(),
            before_hash,
            new_content: content.clone(),
            hunks,
            unified_diff,
            match_kind: None,
        });
    }

    let safe = resolve(ws, rel, Access::Write)?;
    let raw_bytes = read_bounded_bytes(&safe, rel, MAX_EDIT_BYTES)?;
    let before_hash = *blake3::hash(&raw_bytes).as_bytes();
    if let Some(exp) = expected_before_hash {
        if exp != before_hash {
            return Err(EditError::StaleHash {
                path: rel.to_string(),
            });
        }
    }
    let original = String::from_utf8(raw_bytes).map_err(|_| EditError::InvalidIntent {
        message: format!("'{rel}' is not valid UTF-8 text"),
    })?;
    let ending = detect_line_ending(&original);
    let had_trailing_nl = original.ends_with('\n');
    let norm_orig = normalize_to_lf(&original);
    let lang = LanguageId::from_path(safe.as_path());

    let (mut updated_lf, match_kind) = match intent {
        EditIntent::SearchReplace {
            search, replace, ..
        } => {
            let norm_search = normalize_to_lf(search);
            let norm_replace = normalize_to_lf(replace);
            let (out, mk) = search_replace_lf(&norm_orig, &norm_search, &norm_replace)?;
            (out, Some(mk))
        }
        EditIntent::ReplaceLines {
            from_line,
            to_line,
            text,
            ..
        } => (
            apply_replace_lines(&norm_orig, *from_line, *to_line, text)?,
            None,
        ),
        EditIntent::AddImport { import, .. } => (apply_add_import(&norm_orig, import, lang), None),
        EditIntent::RenameSymbol { symbol, to, .. } => (
            apply_rename_symbol(&norm_orig, rel, symbol, to, lang)?,
            None,
        ),
        EditIntent::ReplaceSymbolBody {
            symbol, new_body, ..
        } => {
            let l = require_grammar(intent.op_name(), rel, lang, norm_orig.len())?;
            (
                apply_replace_symbol_body(&norm_orig, rel, symbol, new_body, l)?,
                None,
            )
        }
        EditIntent::InsertAfterSymbol { symbol, code, .. } => {
            let l = require_grammar(intent.op_name(), rel, lang, norm_orig.len())?;
            (apply_insert_after(&norm_orig, rel, symbol, code, l)?, None)
        }
        EditIntent::InsertBeforeSymbol { symbol, code, .. } => {
            let l = require_grammar(intent.op_name(), rel, lang, norm_orig.len())?;
            (apply_insert_before(&norm_orig, rel, symbol, code, l)?, None)
        }
        EditIntent::DeleteSymbol { symbol, .. } => {
            let l = require_grammar(intent.op_name(), rel, lang, norm_orig.len())?;
            (apply_delete_symbol(&norm_orig, rel, symbol, l)?, None)
        }
        EditIntent::CreateFile { .. } => unreachable!("handled above"),
    };

    // Preserve trailing newline discipline.
    if had_trailing_nl && !updated_lf.ends_with('\n') && !updated_lf.is_empty() {
        updated_lf.push('\n');
    } else if !had_trailing_nl && updated_lf.ends_with('\n') {
        updated_lf.pop();
    }

    // Pre-flight syntax re-parse (for supported languages within parse size cap).
    if let Some(l) = lang {
        if l.is_grammar_compiled()
            && norm_orig.len() <= MAX_PARSE_BYTES
            && updated_lf.len() <= MAX_PARSE_BYTES
        {
            verify_no_new_syntax_errors(rel, l, &norm_orig, &updated_lf)?;
        }
    }

    let new_content = restore_line_ending(&updated_lf, ending);
    let (hunks, unified_diff) = build_diff(rel, &original, &new_content);
    Ok(CompiledEdit {
        file: safe.as_path().to_path_buf(),
        rel_path: rel.to_string(),
        before_hash,
        new_content,
        hunks,
        unified_diff,
        match_kind,
    })
}

/// Apply a [`CompiledEdit`] atomically to disk after re-verifying safe-path confinement
/// and confirming the target file has not changed on disk since compilation (`before_hash`).
pub fn apply(edit: &CompiledEdit, ws: &Workspace) -> Result<(), EditError> {
    let access = if edit.file.exists() {
        Access::Write
    } else {
        Access::Create
    };
    let safe = resolve(ws, &edit.rel_path, access)?;
    let current_bytes = if safe.as_path().exists() {
        read_bounded_bytes(&safe, &edit.rel_path, MAX_EDIT_BYTES)?
    } else {
        Vec::new()
    };
    let current_hash = *blake3::hash(&current_bytes).as_bytes();
    if current_hash != edit.before_hash {
        return Err(EditError::StaleHash {
            path: edit.rel_path.clone(),
        });
    }
    kodai_safety::atomic_write(&safe, edit.new_content.as_bytes())?;
    Ok(())
}

/// Check whether `updated` introduces any new tree-sitter `ERROR` or `MISSING` nodes vs `original`.
pub fn verify_no_new_syntax_errors(
    rel_path: &str,
    lang: LanguageId,
    original_lf: &str,
    updated_lf: &str,
) -> Result<(), EditError> {
    let Some(before_tree) = lang.parse_source(original_lf)? else {
        return Ok(());
    };
    let Some(after_tree) = lang.parse_source(updated_lf)? else {
        return Ok(());
    };
    let (before_errs, before_has_err) = collect_syntax_errors(before_tree.root_node());
    let (after_errs, after_has_err) = collect_syntax_errors(after_tree.root_node());

    let mut before_counts: BTreeMap<(u32, u32), usize> = BTreeMap::new();
    for pos in &before_errs {
        *before_counts.entry(*pos).or_insert(0) += 1;
    }
    let mut after_counts: BTreeMap<(u32, u32), usize> = BTreeMap::new();
    for pos in &after_errs {
        *after_counts.entry(*pos).or_insert(0) += 1;
    }

    let first_new_pos = after_counts.iter().find_map(|(pos, count)| {
        let prev = before_counts.get(pos).copied().unwrap_or(0);
        if *count > prev {
            Some(*pos)
        } else {
            None
        }
    });

    let introduced = after_errs.len() > before_errs.len()
        || (after_has_err && !before_has_err)
        || (after_has_err && first_new_pos.is_some());

    if introduced {
        let (line, col) = first_new_pos
            .or_else(|| after_errs.first().copied())
            .unwrap_or((1, 1));
        let snippet = updated_lf
            .lines()
            .nth(line.saturating_sub(1) as usize)
            .unwrap_or("")
            .trim()
            .to_string();
        return Err(EditError::IntroducedSyntaxError {
            file: rel_path.to_string(),
            line,
            snippet: format!("col {col}: `{snippet}`"),
        });
    }
    Ok(())
}

fn collect_syntax_errors(root: Node<'_>) -> (Vec<(u32, u32)>, bool) {
    let has_error = root.has_error();
    let mut errs = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.is_error() || node.is_missing() {
            let pos = node.start_position();
            errs.push((pos.row as u32 + 1, pos.column as u32 + 1));
            if errs.len() >= MAX_SYNTAX_ERRORS {
                break;
            }
            continue;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.has_error() || child.is_missing() || child.is_error() {
                stack.push(child);
            }
        }
    }
    errs.sort();
    (errs, has_error)
}

fn require_grammar(
    op: &'static str,
    file: &str,
    lang: Option<LanguageId>,
    len: usize,
) -> Result<LanguageId, EditError> {
    if len > MAX_PARSE_BYTES {
        return Err(EditError::GrammarUnavailable {
            op,
            file: file.to_string(),
            reason: format!("file exceeds {MAX_PARSE_BYTES} byte parse cap"),
        });
    }
    let Some(l) = lang else {
        return Err(EditError::GrammarUnavailable {
            op,
            file: file.to_string(),
            reason: "unsupported language extension".to_string(),
        });
    };
    if !l.is_grammar_compiled() {
        return Err(EditError::GrammarUnavailable {
            op,
            file: file.to_string(),
            reason: format!("grammar feature for '{}' is not compiled in", l.as_str()),
        });
    }
    Ok(l)
}

fn apply_replace_lines(
    norm_orig: &str,
    from_line: u32,
    to_line: u32,
    text: &str,
) -> Result<String, EditError> {
    if from_line == 0 || to_line < from_line {
        return Err(EditError::InvalidIntent {
            message: format!(
                "invalid line range {from_line}..={to_line} (must be 1-indexed and from <= to)"
            ),
        });
    }
    let mut lines: Vec<&str> = norm_orig.split('\n').collect();
    if norm_orig.ends_with('\n') && lines.last() == Some(&"") {
        lines.pop();
    }
    let start_idx = (from_line - 1) as usize;
    let end_idx = (to_line as usize).min(lines.len());
    if start_idx > lines.len() {
        return Err(EditError::InvalidIntent {
            message: format!(
                "from_line ({from_line}) exceeds file length ({} lines)",
                lines.len()
            ),
        });
    }
    let rep_lf = normalize_to_lf(text);
    let mut out: Vec<&str> = Vec::with_capacity(lines.len());
    out.extend_from_slice(&lines[..start_idx]);
    if !rep_lf.is_empty() {
        out.extend(rep_lf.split('\n'));
    }
    if end_idx <= lines.len() {
        out.extend_from_slice(&lines[end_idx..]);
    }
    Ok(out.join("\n"))
}

fn apply_add_import(norm_orig: &str, import_line: &str, lang: Option<LanguageId>) -> String {
    let trimmed_imp = import_line.trim();
    // Only treat top-level (non-indented) lines as existing imports for idempotency.
    if norm_orig
        .lines()
        .any(|l| !l.starts_with(' ') && !l.starts_with('\t') && l.trim() == trimmed_imp)
    {
        return norm_orig.to_string();
    }

    let lines: Vec<&str> = norm_orig.lines().collect();

    // Handle Go multi-line `import ( ... )` blocks cleanly.
    if lang == Some(LanguageId::Go) {
        if let Some(updated) = insert_go_grouped_import(&lines, trimmed_imp) {
            return updated;
        }
    }

    let mut insert_at = 0usize;
    let mut in_go_import_block = false;
    // Insert only after top-level (unindented) header/import lines; skip nested/function imports.
    for (idx, line) in lines.iter().enumerate() {
        if in_go_import_block {
            insert_at = idx + 1;
            if line.trim() == ")" {
                in_go_import_block = false;
            }
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        let t = line.trim();
        let is_header = match lang {
            Some(LanguageId::Rust) => {
                t.starts_with("use ") || t.starts_with("extern crate ") || t.starts_with("//!")
            }
            Some(LanguageId::Python) => {
                t.starts_with("import ") || t.starts_with("from ") || t.starts_with('#')
            }
            Some(LanguageId::JavaScript | LanguageId::TypeScript | LanguageId::Tsx) => {
                t.starts_with("import ")
                    || t.starts_with("\"use strict\"")
                    || t.starts_with("'use strict'")
            }
            Some(LanguageId::Go) => {
                if t.starts_with("import (") && !t.contains(')') {
                    in_go_import_block = true;
                    true
                } else {
                    t.starts_with("package ") || t.starts_with("import ")
                }
            }
            None => t.starts_with("import ") || t.starts_with("use ") || t.starts_with("#include "),
        };
        if is_header {
            insert_at = idx + 1;
        }
    }

    let mut out: Vec<String> = lines.iter().map(|s| (*s).to_string()).collect();
    out.insert(insert_at, trimmed_imp.to_string());
    out.join("\n")
}

fn insert_go_grouped_import(lines: &[&str], trimmed_imp: &str) -> Option<String> {
    let spec = trimmed_imp
        .strip_prefix("import ")
        .map(str::trim)
        .unwrap_or(trimmed_imp);
    let mut start = None;
    let mut end = None;
    for (idx, line) in lines.iter().enumerate() {
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        let t = line.trim();
        if start.is_none() && t.starts_with("import (") && !t.contains(')') {
            start = Some(idx);
        } else if start.is_some() && t == ")" {
            end = Some(idx);
            break;
        }
    }
    let (s, e) = (start?, end?);
    if lines[s + 1..e].iter().any(|l| l.trim() == spec) {
        return Some(lines.join("\n"));
    }
    let mut out: Vec<String> = lines.iter().map(|l| (*l).to_string()).collect();
    out.insert(e, format!("\t{spec}"));
    Some(out.join("\n"))
}

fn apply_rename_symbol(
    norm_orig: &str,
    rel_path: &str,
    symbol: &str,
    to: &str,
    lang: Option<LanguageId>,
) -> Result<String, EditError> {
    if !is_valid_ident(to) {
        return Err(EditError::InvalidIntent {
            message: format!("replacement identifier `{to}` is not valid"),
        });
    }
    // When grammar is available, validate the symbol exists and rename only AST identifier
    // nodes so strings, comments, and unrelated qualified symbols remain untouched.
    if let Some(l) = lang {
        if l.is_grammar_compiled() && norm_orig.len() <= MAX_PARSE_BYTES {
            let ex = extract_file(l, norm_orig)?;
            let _ = resolve_symbol_in_extraction(rel_path, symbol, &ex.symbols)?;
            if let Some(tree) = l.parse_source(norm_orig)? {
                return Ok(replace_identifier_ast(
                    norm_orig,
                    tree.root_node(),
                    symbol,
                    to,
                ));
            }
        }
    }
    replace_identifier_token_checked(norm_orig, rel_path, symbol, to)
}

fn replace_identifier_ast(source: &str, root: Node<'_>, old: &str, new: &str) -> String {
    let (qual_parent, short_name) = if let Some((p, s)) = old.rsplit_once("::") {
        (Some(p.trim()), s.trim())
    } else if let Some((p, s)) = old.rsplit_once('.') {
        (Some(p.trim()), s.trim())
    } else {
        (None, old.trim())
    };
    let mut replacements: Vec<(usize, usize, String)> = Vec::new();
    let mut stack = vec![root];
    let bytes = source.as_bytes();
    while let Some(node) = stack.pop() {
        let kind = node.kind();
        let is_ident_node = matches!(
            kind,
            "identifier"
                | "type_identifier"
                | "field_identifier"
                | "property_identifier"
                | "shorthand_field_identifier"
                | "shorthand_property_identifier"
                | "shorthand_property_identifier_pattern"
        );
        if is_ident_node && node.child_count() == 0 {
            if let Ok(text) = node.utf8_text(bytes) {
                if text == short_name {
                    if let Some(qp) = qual_parent {
                        if !matches_qualifier_scope(node, qp, bytes) {
                            continue;
                        }
                    } else if is_unrelated_member_access(node) {
                        // Avoid renaming `other.name` / `Other::name` when renaming an unqualified symbol
                        // only if `old` refers to a qualified member? For unqualified top-level renames
                        // keep matching direct identifiers and same-name fields/calls.
                    }
                    let replacement = if is_shorthand_property_or_field(node) {
                        format!("{short_name}: {new}")
                    } else {
                        new.to_string()
                    };
                    replacements.push((node.start_byte(), node.end_byte(), replacement));
                }
            }
            continue;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    if replacements.is_empty() {
        return source.to_string();
    }
    replacements.sort_by_key(|r| (r.0, r.1));
    replacements.dedup_by_key(|r| (r.0, r.1));
    let mut out = String::with_capacity(source.len());
    let mut pos = 0usize;
    for (start, end, rep) in replacements {
        if start >= pos && end <= source.len() {
            out.push_str(&source[pos..start]);
            out.push_str(&rep);
            pos = end;
        }
    }
    out.push_str(&source[pos..]);
    out
}

fn is_shorthand_property_or_field(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "shorthand_property_identifier"
            | "shorthand_property_identifier_pattern"
            | "shorthand_field_identifier"
    ) || node
        .parent()
        .is_some_and(|p| p.kind() == "shorthand_field_initializer")
}

fn is_unrelated_member_access(_node: Node<'_>) -> bool {
    false
}

fn matches_qualifier_scope(node: Node<'_>, qual_parent: &str, bytes: &[u8]) -> bool {
    if let Some(parent) = node.parent() {
        // Explicit `Type::member` / `obj.member` check.
        match parent.kind() {
            "scoped_identifier" => {
                if let Some(name_n) = parent.child_by_field_name("name") {
                    if name_n.id() == node.id() {
                        if let Some(path_n) = parent.child_by_field_name("path") {
                            let path_txt = path_n.utf8_text(bytes).unwrap_or("");
                            return path_txt == qual_parent
                                || path_txt.ends_with(&format!("::{qual_parent}"));
                        }
                    }
                }
            }
            "field_expression" | "member_expression" | "attribute" => {
                let target_field = if parent.kind() == "attribute" {
                    "attribute"
                } else if parent.kind() == "member_expression" {
                    "property"
                } else {
                    "field"
                };
                if let Some(member_n) = parent.child_by_field_name(target_field) {
                    if member_n.id() == node.id() {
                        let obj = parent
                            .child_by_field_name("value")
                            .or_else(|| parent.child_by_field_name("object"));
                        if let Some(obj_n) = obj {
                            let obj_txt = obj_n.utf8_text(bytes).unwrap_or("");
                            if obj_txt == qual_parent {
                                return true;
                            }
                            if !matches!(obj_txt, "self" | "this" | "cls") {
                                return false;
                            }
                            // For `self`/`this`/`cls`, fall through to verify enclosing container matches `qual_parent`.
                        }
                    }
                }
            }
            _ => {}
        }
    }
    // Otherwise require enclosing container (`impl`, `class`, `trait`, `mod`) to match `qual_parent`.
    let mut cur = node.parent();
    while let Some(anc) = cur {
        let name_field = match anc.kind() {
            "impl_item" => anc.child_by_field_name("type"),
            "class_definition"
            | "class_declaration"
            | "abstract_class_declaration"
            | "trait_item"
            | "mod_item" => anc.child_by_field_name("name"),
            _ => None,
        };
        if let Some(nn) = name_field {
            let txt = nn
                .utf8_text(bytes)
                .unwrap_or("")
                .split('<')
                .next()
                .unwrap_or("")
                .trim();
            return txt == qual_parent;
        }
        cur = anc.parent();
    }
    false
}

fn apply_replace_symbol_body(
    norm_orig: &str,
    rel_path: &str,
    symbol: &str,
    new_body: &str,
    lang: LanguageId,
) -> Result<String, EditError> {
    let ex = extract_file(lang, norm_orig)?;
    let target = resolve_symbol_in_extraction(rel_path, symbol, &ex.symbols)?;
    let (Some(body_start), Some(body_end)) = (target.body_start_byte, target.body_end_byte) else {
        return Err(EditError::InvalidIntent {
            message: format!(
                "symbol `{}` ({}) in {rel_path} has no replaceable body block",
                target.name, target.kind
            ),
        });
    };

    let sym_line = line_at_byte(norm_orig, target.node_start_byte);
    let base_indent = leading_indent(sym_line);
    let unit = detect_indent_unit(norm_orig);
    let inner_indent = format!("{base_indent}{unit}");

    let mut python_needs_newline = false;
    let (body_start, raw_body) = if lang == LanguageId::Python {
        // tree-sitter-python's `block` starts at the first statement token, after leading indent.
        let line_start = norm_orig[..body_start].rfind('\n').map_or(0, |p| p + 1);
        let prefix = &norm_orig[line_start..body_start];
        let adjusted = if prefix.bytes().all(|b| b == b' ' || b == b'\t') {
            line_start
        } else {
            // Single-line Python suite like `def f(): return 0` needs a newline before the new block.
            python_needs_newline = true;
            body_start
        };
        (adjusted, &norm_orig[adjusted..body_end])
    } else {
        (body_start, &norm_orig[body_start..body_end])
    };
    let replacement = if lang == LanguageId::Python {
        let rebased = rebase_indent(new_body, &inner_indent);
        let body = if rebased.trim().is_empty() {
            format!("{inner_indent}pass")
        } else {
            rebased
        };
        if python_needs_newline {
            format!("\n{body}")
        } else {
            body
        }
    } else if is_single_balanced_brace_block(raw_body) {
        let trimmed = new_body.trim();
        let inner = if is_single_balanced_brace_block(trimmed) {
            trimmed[1..trimmed.len() - 1].to_string()
        } else {
            trimmed.to_string()
        };
        if inner.trim().is_empty() {
            "{}".to_string()
        } else {
            let rebased = rebase_indent(&inner, &inner_indent);
            format!("{{\n{rebased}\n{base_indent}}}")
        }
    } else {
        rebase_indent(new_body, base_indent)
    };

    let mut out = String::with_capacity(norm_orig.len() + replacement.len());
    out.push_str(&norm_orig[..body_start]);
    out.push_str(&replacement);
    out.push_str(&norm_orig[body_end..]);
    Ok(out)
}

fn is_single_balanced_brace_block(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'{' || bytes[bytes.len() - 1] != b'}' {
        return false;
    }
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => {
                let quote = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == quote {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i += 2;
                continue;
            }
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 && i + 1 < bytes.len() {
                    return false;
                }
            }
            _ => {}
        }
        i += 1;
    }
    depth == 0
}

fn apply_insert_after(
    norm_orig: &str,
    rel_path: &str,
    symbol: &str,
    code: &str,
    lang: LanguageId,
) -> Result<String, EditError> {
    let ex = extract_file(lang, norm_orig)?;
    let target = resolve_symbol_in_extraction(rel_path, symbol, &ex.symbols)?;
    let base_indent = leading_indent(line_at_byte(norm_orig, target.node_start_byte));
    let rebased = rebase_indent(code, base_indent);

    let insert_pos = target.node_end_byte;
    let mut out = String::with_capacity(norm_orig.len() + rebased.len() + 4);
    out.push_str(&norm_orig[..insert_pos]);
    out.push_str("\n\n");
    out.push_str(&rebased);
    out.push_str(&norm_orig[insert_pos..]);
    Ok(out)
}

fn apply_insert_before(
    norm_orig: &str,
    rel_path: &str,
    symbol: &str,
    code: &str,
    lang: LanguageId,
) -> Result<String, EditError> {
    let ex = extract_file(lang, norm_orig)?;
    let target = resolve_symbol_in_extraction(rel_path, symbol, &ex.symbols)?;
    let line_start = line_start_byte(norm_orig, target.start_line);
    let node_line_start = norm_orig[..target.node_start_byte.min(norm_orig.len())]
        .rfind('\n')
        .map_or(0, |p| p + 1);
    let prefix = &norm_orig[node_line_start..target.node_start_byte.min(norm_orig.len())];
    let shares_line = !prefix.bytes().all(|b| b == b' ' || b == b'\t');
    let base_indent = leading_indent(line_at_byte(norm_orig, target.node_start_byte));

    let mut out = String::with_capacity(norm_orig.len() + code.len() + 8);
    if shares_line {
        let rebased = rebase_indent(code, base_indent);
        let pos = target.node_start_byte;
        out.push_str(&norm_orig[..pos]);
        out.push('\n');
        out.push_str(&rebased);
        out.push_str("\n\n");
        out.push_str(base_indent);
        out.push_str(&norm_orig[pos..]);
    } else {
        let rebased = rebase_indent(code, base_indent);
        out.push_str(&norm_orig[..line_start]);
        out.push_str(&rebased);
        out.push_str("\n\n");
        out.push_str(&norm_orig[line_start..]);
    }
    Ok(out)
}

fn apply_delete_symbol(
    norm_orig: &str,
    rel_path: &str,
    symbol: &str,
    lang: LanguageId,
) -> Result<String, EditError> {
    let ex = extract_file(lang, norm_orig)?;
    let target = resolve_symbol_in_extraction(rel_path, symbol, &ex.symbols)?;
    let line_start = line_start_byte(norm_orig, target.start_line);
    let node_line_start = norm_orig[..target.node_start_byte.min(norm_orig.len())]
        .rfind('\n')
        .map_or(0, |p| p + 1);
    let prefix = &norm_orig[node_line_start..target.node_start_byte.min(norm_orig.len())];
    let shares_start_line = !prefix.bytes().all(|b| b == b' ' || b == b'\t');
    let start = if shares_start_line {
        target.node_start_byte
    } else {
        line_start
    };

    let mut end = target.node_end_byte;
    let rest_of_line_end = norm_orig[end..]
        .find('\n')
        .map_or(norm_orig.len(), |off| end + off);
    let shares_end_line = !norm_orig[end..rest_of_line_end]
        .bytes()
        .all(|b| b == b' ' || b == b'\t');
    if !shares_end_line && !shares_start_line {
        end = rest_of_line_end;
        if norm_orig.as_bytes().get(end) == Some(&b'\n') {
            end += 1;
        }
        // Collapse one extra blank line immediately following deletion if present.
        if norm_orig.as_bytes().get(end) == Some(&b'\n') {
            end += 1;
        }
    }
    let mut out = String::with_capacity(norm_orig.len());
    out.push_str(&norm_orig[..start]);
    out.push_str(&norm_orig[end..]);
    Ok(out)
}

fn resolve_symbol_in_extraction<'a>(
    rel_path: &str,
    requested: &str,
    symbols: &'a [ExtractedSymbol],
) -> Result<&'a ExtractedSymbol, EditError> {
    let (qual_parent, short_name) = if let Some((p, s)) = requested.rsplit_once("::") {
        (Some(p.trim()), s.trim())
    } else if let Some((p, s)) = requested.rsplit_once('.') {
        (Some(p.trim()), s.trim())
    } else {
        (None, requested.trim())
    };

    let exact_matches: Vec<&ExtractedSymbol> = symbols
        .iter()
        .filter(|sym| {
            if sym.name != short_name {
                return false;
            }
            if let Some(qp) = qual_parent {
                sym.parent_idx
                    .and_then(|idx| symbols.get(idx))
                    .is_some_and(|p| p.name == qp)
            } else {
                true
            }
        })
        .collect();

    if exact_matches.len() == 1 {
        return Ok(exact_matches[0]);
    }
    if exact_matches.len() > 1 {
        let candidates = to_candidates(&exact_matches, symbols);
        let candidates_fmt = EditError::format_candidates(&candidates);
        return Err(EditError::AmbiguousSymbol {
            file: rel_path.to_string(),
            symbol: requested.to_string(),
            candidates,
            candidates_fmt,
        });
    }

    // Fuzzy suggestions via Levenshtein distance.
    let q_lower = short_name.to_ascii_lowercase();
    let mut scored: Vec<(usize, &ExtractedSymbol)> = symbols
        .iter()
        .map(|s| (levenshtein(&q_lower, &s.name.to_ascii_lowercase()), s))
        .collect();
    scored.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.start_line.cmp(&b.1.start_line))
    });
    let max_dist = (q_lower.len() / 2).clamp(2, 5);
    let close: Vec<&ExtractedSymbol> = scored
        .into_iter()
        .filter(|(d, _)| *d <= max_dist)
        .take(5)
        .map(|(_, s)| s)
        .collect();
    let candidates = to_candidates(&close, symbols);
    let candidates_fmt = EditError::format_candidates(&candidates);
    Err(EditError::SymbolNotFound {
        file: rel_path.to_string(),
        symbol: requested.to_string(),
        candidates,
        candidates_fmt,
    })
}

fn to_candidates(list: &[&ExtractedSymbol], all: &[ExtractedSymbol]) -> Vec<SymbolCandidate> {
    list.iter()
        .map(|s| {
            let qualified = s
                .parent_idx
                .and_then(|idx| all.get(idx))
                .map(|p| format!("{}::{}", p.name, s.name))
                .unwrap_or_else(|| s.name.clone());
            SymbolCandidate {
                name: qualified,
                kind: s.kind.clone(),
                start_line: s.start_line,
            }
        })
        .collect()
}

fn line_at_byte(text: &str, byte_idx: usize) -> &str {
    let safe_idx = byte_idx.min(text.len());
    let start = text[..safe_idx].rfind('\n').map_or(0, |p| p + 1);
    let end = text[safe_idx..]
        .find('\n')
        .map_or(text.len(), |p| safe_idx + p);
    &text[start..end]
}

fn line_start_byte(text: &str, line_1_indexed: u32) -> usize {
    if line_1_indexed <= 1 {
        return 0;
    }
    let mut line = 1u32;
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' {
            line += 1;
            if line == line_1_indexed {
                return i + 1;
            }
        }
    }
    text.len()
}

fn is_valid_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn replace_identifier_token_checked(
    source: &str,
    rel_path: &str,
    old: &str,
    new: &str,
) -> Result<String, EditError> {
    if old.is_empty() {
        return Ok(source.to_string());
    }
    let protected_spans = comment_or_string_mask(source);
    let mut out = String::with_capacity(source.len());
    let mut i = 0usize;
    while i < source.len() {
        if source[i..].starts_with(old) {
            let before_ok = source[..i]
                .chars()
                .next_back()
                .is_none_or(|c| !is_ident_char(c));
            let after_idx = i + old.len();
            let after_ok = source[after_idx..]
                .chars()
                .next()
                .is_none_or(|c| !is_ident_char(c));
            if before_ok && after_ok {
                if protected_spans.get(i).copied().unwrap_or(false) {
                    return Err(EditError::InvalidIntent {
                        message: format!(
                            "fallback text rename of `{old}` in '{rel_path}' would touch a comment or string literal; use `search_replace` instead"
                        ),
                    });
                }
                out.push_str(new);
                i = after_idx;
                continue;
            }
        }
        if let Some(ch) = source[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    Ok(out)
}

fn comment_or_string_mask(source: &str) -> Vec<bool> {
    let bytes = source.as_bytes();
    let mut mask = vec![false; bytes.len()];
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                mask[i] = true;
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                mask[i] = true;
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            mask[i] = true;
            mask[i + 1] = true;
            i += 2;
            while i < bytes.len() {
                mask[i] = true;
                if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    mask[i + 1] = true;
                    i += 2;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            mask[i] = true;
            i += 1;
            while i < bytes.len() {
                mask[i] = true;
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    mask[i + 1] = true;
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    mask
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn build_diff(rel_path: &str, before: &str, after: &str) -> (Vec<Hunk>, String) {
    let diff = TextDiff::from_lines(before, after);
    let unified = diff
        .unified_diff()
        .context_radius(3)
        .header(rel_path, rel_path)
        .to_string();

    let mut hunks = Vec::new();
    for group in diff.grouped_ops(3) {
        let Some(first) = group.first() else {
            continue;
        };
        let Some(last) = group.last() else {
            continue;
        };
        let old_start = first.old_range().start + 1;
        let old_lines = last.old_range().end.saturating_sub(first.old_range().start);
        let new_start = first.new_range().start + 1;
        let new_lines = last.new_range().end.saturating_sub(first.new_range().start);
        let mut lines = Vec::new();
        for op in group {
            for change in diff.iter_changes(&op) {
                let sign = match change.tag() {
                    ChangeTag::Delete => '-',
                    ChangeTag::Insert => '+',
                    ChangeTag::Equal => ' ',
                };
                lines.push(format!("{sign}{}", change.value().trim_end_matches('\n')));
            }
        }
        hunks.push(Hunk {
            old_start,
            old_lines,
            new_start,
            new_lines,
            lines,
        });
    }
    (hunks, unified)
}
