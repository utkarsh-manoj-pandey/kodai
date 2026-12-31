//! Tree-sitter extraction of symbols, signatures, parent nesting, and imports.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use tree_sitter::{Node, QueryCursor, StreamingIterator};

use crate::error::IndexError;
use crate::language::LanguageId;

/// Maximum length of a stored symbol signature line.
pub const MAX_SIGNATURE_CHARS: usize = 160;
/// Maximum symbols retained per file to bound index memory and DB growth.
pub const MAX_SYMBOLS_PER_FILE: usize = 2_000;
/// Maximum imports retained per file.
pub const MAX_IMPORTS_PER_FILE: usize = 512;

/// Extracted symbol definition from a source file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedSymbol {
    /// Short identifier name (e.g. `parse_config` or `MyStruct`).
    pub name: String,
    /// Symbol kind (`fn`, `struct`, `enum`, `trait`, `type`, `const`, `static`, `mod`, `impl`, `class`, `interface`, `method`).
    pub kind: String,
    /// Compact single-line signature.
    pub signature: String,
    /// 1-indexed start line (includes doc-comments/attributes/decorators when requested).
    pub start_line: u32,
    /// 1-indexed end line.
    pub end_line: u32,
    /// Optional index of the enclosing parent symbol in the returned slice.
    pub parent_idx: Option<usize>,
    /// Exact byte offset of the symbol definition node (excluding leading doc comments).
    pub node_start_byte: usize,
    /// Exact byte offset end of the symbol definition node.
    pub node_end_byte: usize,
    /// Exact byte offset of the body block (if present on the AST node).
    pub body_start_byte: Option<usize>,
    /// Exact byte offset end of the body block (if present on the AST node).
    pub body_end_byte: Option<usize>,
}

/// Extracted import target string from a source file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedImport {
    /// Raw normalized import target (quotes trimmed for JS/TS/Go).
    pub target: String,
}

/// Combined extraction result for a single file.
#[derive(Debug, Clone, Default)]
pub struct FileExtraction {
    /// Extracted symbols sorted deterministically by `(start_line, name, kind)`.
    pub symbols: Vec<ExtractedSymbol>,
    /// Extracted imports sorted and deduplicated.
    pub imports: Vec<ExtractedImport>,
}

/// Extract symbols and imports from `source` for `lang`.
///
/// Returns an empty [`FileExtraction`] when the grammar for `lang` is not compiled in.
pub fn extract_file(lang: LanguageId, source: &str) -> Result<FileExtraction, IndexError> {
    let Some(_language) = lang.language() else {
        return Ok(FileExtraction::default());
    };
    let Some(tree) = lang.parse_source(source)? else {
        return Ok(FileExtraction::default());
    };
    let root = tree.root_node();
    let bytes = source.as_bytes();
    let source_lines: Vec<&str> = source.lines().collect();

    // 1. Symbols (reuse lazily compiled query)
    let sym_query = lang
        .compiled_symbols_query()
        .ok_or_else(|| IndexError::Parse {
            lang: lang.as_str().to_string(),
            message: "failed to compile symbols query".to_string(),
        })?;
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(sym_query, root, bytes);

    let mut symbols: Vec<ExtractedSymbol> = Vec::new();
    let mut seen_symbols: HashSet<(String, String, usize, usize)> = HashSet::new();
    while let Some(m) = matches.next() {
        if symbols.len() >= MAX_SYMBOLS_PER_FILE {
            break;
        }
        let mut def_node: Option<Node<'_>> = None;
        let mut name_node: Option<Node<'_>> = None;
        let mut kind = "symbol";

        for cap in m.captures {
            let cap_name = sym_query.capture_names()[cap.index as usize];
            if let Some(k) = cap_name.strip_prefix("symbol.") {
                def_node = Some(cap.node);
                kind = k;
            } else if cap_name == "name" {
                name_node = Some(cap.node);
            }
        }

        let (Some(def), Some(name_n)) = (def_node, name_node) else {
            continue;
        };
        let Ok(raw_name) = name_n.utf8_text(bytes) else {
            continue;
        };
        let name = normalize_symbol_name(raw_name, kind);
        if name.is_empty() {
            continue;
        }

        let raw_start_line = def.start_position().row as u32 + 1;
        let end_line = def.end_position().row as u32 + 1;
        let start_line = extend_for_leading_docs(&source_lines, raw_start_line, lang);
        let signature = extract_signature(def, bytes);
        let body = find_body_node(def);

        // Refine `fn` nested inside a class/impl to `method` in Python/Rust.
        let refined_kind = if kind == "fn" && has_enclosing_type(def) {
            "method"
        } else {
            kind
        };

        // Deduplicate exact same (name, kind, byte range) in O(1).
        if !seen_symbols.insert((
            name.clone(),
            refined_kind.to_string(),
            def.start_byte(),
            def.end_byte(),
        )) {
            continue;
        }

        symbols.push(ExtractedSymbol {
            name,
            kind: refined_kind.to_string(),
            signature,
            start_line,
            end_line,
            parent_idx: None,
            node_start_byte: def.start_byte(),
            node_end_byte: def.end_byte(),
            body_start_byte: body.map(|b| b.start_byte()),
            body_end_byte: body.map(|b| b.end_byte()),
        });
    }

    // Sort containers before children when start bytes match so `parent_idx < i` holds.
    symbols.sort_by(|a, b| {
        a.node_start_byte
            .cmp(&b.node_start_byte)
            .then_with(|| b.node_end_byte.cmp(&a.node_end_byte))
            .then_with(|| a.name.cmp(&b.name))
    });

    // Assign parent indices to the tightest enclosing container symbol (`impl`, `class`, `trait`, `mod`).
    for i in 0..symbols.len() {
        let child_start = symbols[i].node_start_byte;
        let child_end = symbols[i].node_end_byte;
        let mut best: Option<(usize, usize)> = None;
        for (j, cand) in symbols.iter().enumerate() {
            if j == i {
                continue;
            }
            if !matches!(
                cand.kind.as_str(),
                "impl" | "class" | "trait" | "mod" | "interface"
            ) {
                continue;
            }
            if cand.node_start_byte <= child_start
                && cand.node_end_byte >= child_end
                && (cand.node_start_byte != child_start || cand.node_end_byte != child_end)
            {
                let span = cand.node_end_byte - cand.node_start_byte;
                if best.is_none_or(|(_, best_span)| span < best_span) {
                    best = Some((j, span));
                }
            }
        }
        symbols[i].parent_idx = best.map(|(j, _)| j);
    }

    // 2. Imports (reuse lazily compiled query)
    let imp_query = lang
        .compiled_imports_query()
        .ok_or_else(|| IndexError::Parse {
            lang: lang.as_str().to_string(),
            message: "failed to compile imports query".to_string(),
        })?;
    let mut imp_cursor = QueryCursor::new();
    let mut imp_matches = imp_cursor.matches(imp_query, root, bytes);
    let mut imports: Vec<ExtractedImport> = Vec::new();
    let mut seen_imports: HashSet<String> = HashSet::new();
    while let Some(m) = imp_matches.next() {
        if imports.len() >= MAX_IMPORTS_PER_FILE {
            break;
        }
        for cap in m.captures {
            if let Ok(raw) = cap.node.utf8_text(bytes) {
                let target = raw
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'' || c == '`')
                    .to_string();
                if !target.is_empty() && seen_imports.insert(target.clone()) {
                    imports.push(ExtractedImport { target });
                }
            }
        }
    }
    imports.sort_by(|a, b| a.target.cmp(&b.target));

    Ok(FileExtraction { symbols, imports })
}

fn normalize_symbol_name(raw: &str, kind: &str) -> String {
    let trimmed = raw.trim();
    if kind == "impl" {
        // Turn `Foo<T>` into `Foo`, keeping path prefixes like `crate::Foo`.
        trimmed
            .split('<')
            .next()
            .unwrap_or(trimmed)
            .trim()
            .to_string()
    } else {
        trimmed.to_string()
    }
}

fn has_enclosing_type(node: Node<'_>) -> bool {
    let mut cur = node.parent();
    while let Some(p) = cur {
        if matches!(
            p.kind(),
            "impl_item"
                | "trait_item"
                | "class_definition"
                | "class_declaration"
                | "abstract_class_declaration"
        ) {
            return true;
        }
        cur = p.parent();
    }
    false
}

fn find_body_node(def: Node<'_>) -> Option<Node<'_>> {
    if let Some(body) = def.child_by_field_name("body") {
        return Some(body);
    }
    let mut cursor = def.walk();
    let found = def.children(&mut cursor).find(|c| {
        matches!(
            c.kind(),
            "block" | "statement_block" | "declaration_list" | "field_declaration_list"
        )
    });
    found
}

fn extract_signature(def: Node<'_>, bytes: &[u8]) -> String {
    let text = def.utf8_text(bytes).unwrap_or("");
    let header = text.split('{').next().unwrap_or(text);
    let collapsed = header
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    // Trim trailing Python colon only if overly verbose? Keep colon for clarity.
    let mut out = String::new();
    for (idx, ch) in collapsed.chars().enumerate() {
        if idx >= MAX_SIGNATURE_CHARS {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn extend_for_leading_docs(lines: &[&str], raw_start_line: u32, lang: LanguageId) -> u32 {
    if raw_start_line <= 1 {
        return raw_start_line;
    }
    let prefixes = lang.line_comment_prefixes();
    let mut start = raw_start_line;
    while start > 1 {
        let Some(prev) = lines.get((start - 2) as usize) else {
            break;
        };
        let trimmed = prev.trim_start();
        if trimmed.is_empty() {
            break;
        }
        let is_doc_or_attr = prefixes.iter().any(|p| trimmed.starts_with(p))
            || (lang == LanguageId::Rust && trimmed.ends_with("]"));
        if is_doc_or_attr {
            start -= 1;
        } else {
            break;
        }
    }
    start
}
