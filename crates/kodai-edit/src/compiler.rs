//! Core K4 compiler: resolve safe path -> splice -> pre-flight tree-sitter re-parse -> diff hunks.

use std::path::PathBuf;

use kodai_index::{extract_file, levenshtein, ExtractedSymbol, LanguageId};
use kodai_safety::{resolve, Access, Workspace};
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
    /// BLAKE3 hex hash of original bytes (zeros for `CreateFile` when missing).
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
        let safe = resolve(ws, rel, Access::Create)?;
        let before = if safe.as_path().exists() {
            std::fs::read_to_string(safe.as_path()).unwrap_or_default()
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
    let raw_bytes = std::fs::read(safe.as_path()).map_err(|source| EditError::Io {
        path: rel.to_string(),
        source,
    })?;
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
        std::fs::read(safe.as_path()).map_err(|source| EditError::Io {
            path: edit.rel_path.clone(),
            source,
        })?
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
    let before_errs = collect_syntax_errors(before_tree.root_node());
    let after_errs = collect_syntax_errors(after_tree.root_node());
    if after_errs.len() > before_errs.len() {
        let (line, col) = after_errs[0];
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

fn collect_syntax_errors(root: Node<'_>) -> Vec<(u32, u32)> {
    let mut errs = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.is_error() || node.is_missing() {
            let pos = node.start_position();
            errs.push((pos.row as u32 + 1, pos.column as u32 + 1));
            if errs.len() >= 16 {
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
    errs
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
    if norm_orig.lines().any(|l| l.trim() == trimmed_imp) {
        return norm_orig.to_string();
    }
    let lines: Vec<&str> = norm_orig.lines().collect();
    let mut insert_at = 0usize;

    // Insert after module doc comments / package line / existing imports.
    for (idx, line) in lines.iter().enumerate() {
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
            Some(LanguageId::Go) => t.starts_with("package ") || t.starts_with("import "),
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
    // nodes so strings and comments remain untouched.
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
    Ok(replace_identifier_token(norm_orig, symbol, to))
}

fn replace_identifier_ast(source: &str, root: Node<'_>, old: &str, new: &str) -> String {
    let (_, short_name) = old
        .rsplit_once("::")
        .or_else(|| old.rsplit_once('.'))
        .unwrap_or(("", old));
    let mut ranges: Vec<(usize, usize)> = Vec::new();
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
                    ranges.push((node.start_byte(), node.end_byte()));
                }
            }
            continue;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    if ranges.is_empty() {
        return source.to_string();
    }
    ranges.sort_by_key(|r| r.0);
    ranges.dedup();
    let mut out = String::with_capacity(source.len());
    let mut pos = 0usize;
    for (start, end) in ranges {
        if start >= pos && end <= source.len() {
            out.push_str(&source[pos..start]);
            out.push_str(new);
            pos = end;
        }
    }
    out.push_str(&source[pos..]);
    out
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

    let (body_start, raw_body) = if lang == LanguageId::Python {
        // tree-sitter-python's `block` starts at the first statement token, after leading indent.
        let line_start = norm_orig[..body_start].rfind('\n').map_or(0, |p| p + 1);
        let prefix = &norm_orig[line_start..body_start];
        let adjusted = if prefix.bytes().all(|b| b == b' ' || b == b'\t') {
            line_start
        } else {
            body_start
        };
        (adjusted, &norm_orig[adjusted..body_end])
    } else {
        (body_start, &norm_orig[body_start..body_end])
    };
    let replacement = if lang == LanguageId::Python {
        let rebased = rebase_indent(new_body, &inner_indent);
        if rebased.trim().is_empty() {
            format!("{inner_indent}pass")
        } else {
            rebased
        }
    } else if raw_body.starts_with('{') && raw_body.ends_with('}') {
        let trimmed = new_body.trim();
        let inner = if trimmed.starts_with('{') && trimmed.ends_with('}') {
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
    let base_indent = leading_indent(line_at_byte(norm_orig, target.node_start_byte));
    let rebased = rebase_indent(code, base_indent);

    let mut out = String::with_capacity(norm_orig.len() + rebased.len() + 4);
    out.push_str(&norm_orig[..line_start]);
    out.push_str(&rebased);
    out.push_str("\n\n");
    out.push_str(&norm_orig[line_start..]);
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
    let start = line_start_byte(norm_orig, target.start_line);
    let mut end = target.node_end_byte;
    if norm_orig.as_bytes().get(end) == Some(&b'\n') {
        end += 1;
    }
    // Collapse one extra blank line immediately following deletion if present.
    if norm_orig.as_bytes().get(end) == Some(&b'\n') {
        end += 1;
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

fn replace_identifier_token(source: &str, old: &str, new: &str) -> String {
    if old.is_empty() {
        return source.to_string();
    }
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if source[i..].starts_with(old) {
            let before_ok = i == 0 || !is_ident_byte(bytes[i - 1]);
            let after_idx = i + old.len();
            let after_ok = after_idx >= bytes.len() || !is_ident_byte(bytes[after_idx]);
            if before_ok && after_ok {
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
    out
}

const fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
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
