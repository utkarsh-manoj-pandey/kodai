//! Line-ending detection, indentation re-basing, and whitespace-tolerant matching.

use crate::error::EditError;

/// Which matching tier succeeded for `SearchReplace`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchKind {
    /// Byte-exact (after line-ending normalization).
    Exact,
    /// Line-by-line match after `.trim()`.
    TrimmedLine,
    /// Line-by-line match after collapsing internal runs of whitespace.
    NormalizedWhitespace,
}

impl std::fmt::Display for MatchKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exact => f.write_str("exact"),
            Self::TrimmedLine => f.write_str("trimmed-line"),
            Self::NormalizedWhitespace => f.write_str("normalized-whitespace"),
        }
    }
}

/// Detected line-ending convention of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    /// Unix `\n`.
    Lf,
    /// Windows `\r\n`.
    Crlf,
}

/// Detect dominant line ending in `text`.
#[must_use]
pub fn detect_line_ending(text: &str) -> LineEnding {
    let crlf = text.matches("\r\n").count();
    let lf = text.matches('\n').count().saturating_sub(crlf);
    if crlf > lf {
        LineEnding::Crlf
    } else {
        LineEnding::Lf
    }
}

/// Convert `\r\n` to `\n`.
#[must_use]
pub fn normalize_to_lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// Apply `ending` to LF-normalized text.
#[must_use]
pub fn restore_line_ending(lf_text: &str, ending: LineEnding) -> String {
    match ending {
        LineEnding::Lf => lf_text.to_string(),
        LineEnding::Crlf => lf_text.replace('\n', "\r\n"),
    }
}

/// Extract leading horizontal whitespace (`' '` / `'\t'`) of a line.
#[must_use]
pub fn leading_indent(line: &str) -> &str {
    let end = line
        .find(|c: char| c != ' ' && c != '\t')
        .unwrap_or(line.len());
    &line[..end]
}

/// Return the indentation unit of `text` (first indented line's tab vs 2/4 spaces, default 4 spaces).
#[must_use]
pub fn detect_indent_unit(text: &str) -> &'static str {
    for line in text.lines() {
        let ind = leading_indent(line);
        if ind.is_empty() {
            continue;
        }
        if ind.starts_with('\t') {
            return "\t";
        }
        if ind.len() == 2 {
            return "  ";
        }
        if ind.len() >= 4 {
            return "    ";
        }
    }
    "    "
}

/// Visual column width of a horizontal tab stop used when computing indentation.
const TAB_WIDTH: usize = 4;

fn visual_indent_width(indent: &str) -> usize {
    let mut col = 0usize;
    for b in indent.bytes() {
        if b == b'\t' {
            col += TAB_WIDTH - (col % TAB_WIDTH);
        } else {
            col += 1;
        }
    }
    col
}

fn strip_visual_indent(line: &str, target_cols: usize) -> &str {
    let mut col = 0usize;
    let mut byte_idx = 0usize;
    for b in line.bytes() {
        if col >= target_cols {
            break;
        }
        match b {
            b' ' => {
                col += 1;
                byte_idx += 1;
            }
            b'\t' => {
                let next_col = col + (TAB_WIDTH - (col % TAB_WIDTH));
                if next_col > target_cols {
                    // Preserve remainder if target falls inside a tab stop.
                    break;
                }
                col = next_col;
                byte_idx += 1;
            }
            _ => break,
        }
    }
    &line[byte_idx..]
}

/// Re-base `snippet` so its minimum non-empty indentation becomes `target_indent`.
///
/// Tabs are expanded to 4-column visual stops when comparing indentation widths.
#[must_use]
pub fn rebase_indent(snippet: &str, target_indent: &str) -> String {
    let lf = normalize_to_lf(snippet);
    let min_indent = lf
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| visual_indent_width(leading_indent(l)))
        .min()
        .unwrap_or(0);

    let lines: Vec<String> = lf
        .lines()
        .map(|line| {
            if line.trim().is_empty() {
                String::new()
            } else {
                let stripped = strip_visual_indent(line, min_indent);
                format!("{target_indent}{stripped}")
            }
        })
        .collect();

    lines.join("\n")
}

/// Perform whitespace-tolerant search/replace on LF-normalized strings.
pub fn search_replace_lf(
    norm_orig: &str,
    norm_search: &str,
    norm_replace: &str,
) -> Result<(String, MatchKind), EditError> {
    if norm_search.is_empty() {
        return Err(EditError::InvalidIntent {
            message: "`search` cannot be empty".to_string(),
        });
    }

    // 1. Exact
    let exact: Vec<(usize, &str)> = norm_orig.match_indices(norm_search).collect();
    if exact.len() == 1 {
        return Ok((
            norm_orig.replacen(norm_search, norm_replace, 1),
            MatchKind::Exact,
        ));
    }
    if exact.len() > 1 {
        return Err(EditError::MatchFailed {
            message: format!(
                "found {} exact matches for `search`; include more surrounding lines to make it unique",
                exact.len()
            ),
        });
    }

    let orig_lines: Vec<&str> = norm_orig.split('\n').collect();
    let search_lines: Vec<&str> = norm_search.split('\n').collect();
    if orig_lines.len() < search_lines.len() {
        return Err(EditError::MatchFailed {
            message: "`search` block did not match any lines in file".to_string(),
        });
    }

    // 2. Trimmed-line match
    if let Some(res) = try_line_match(
        &orig_lines,
        &search_lines,
        norm_replace,
        |l| l.trim().to_string(),
        MatchKind::TrimmedLine,
    )? {
        return Ok(res);
    }

    // 3. Normalized internal whitespace match
    if let Some(res) = try_line_match(
        &orig_lines,
        &search_lines,
        norm_replace,
        collapse_ws,
        MatchKind::NormalizedWhitespace,
    )? {
        return Ok(res);
    }

    Err(EditError::MatchFailed {
        message: "`search` block did not match (tried exact, trimmed-line, and normalized-whitespace matching); re-read the file".to_string(),
    })
}

fn try_line_match(
    orig_lines: &[&str],
    search_lines: &[&str],
    norm_replace: &str,
    normalize: fn(&str) -> String,
    kind: MatchKind,
) -> Result<Option<(String, MatchKind)>, EditError> {
    let orig_norm: Vec<String> = orig_lines.iter().map(|s| normalize(s)).collect();
    let target_norm: Vec<String> = search_lines.iter().map(|s| normalize(s)).collect();
    let mut starts = Vec::new();
    for i in 0..=orig_norm.len() - target_norm.len() {
        if orig_norm[i..i + target_norm.len()] == target_norm[..] {
            starts.push(i);
        }
    }

    match starts.as_slice() {
        [] => Ok(None),
        [start] => {
            let mut out: Vec<&str> = Vec::with_capacity(orig_lines.len());
            out.extend_from_slice(&orig_lines[..*start]);
            out.extend(norm_replace.split('\n'));
            out.extend_from_slice(&orig_lines[*start + search_lines.len()..]);
            Ok(Some((out.join("\n"), kind)))
        }
        many => Err(EditError::MatchFailed {
            message: format!(
                "{kind} search matched {} locations; include more surrounding context",
                many.len()
            ),
        }),
    }
}

fn collapse_ws(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}
