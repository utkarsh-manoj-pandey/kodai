//! Diagnostic parsing and trimming for rustc, tsc, pytest, and go outputs.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

/// Maximum bytes retained in trimmed diagnostic output sent back to the model.
pub const MAX_TRIMMED_VERIFY_BYTES: usize = 8 * 1024;

/// A single structured compiler/test diagnostic (`file:line:message`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    /// Source file path (if parsed).
    pub file: Option<String>,
    /// 1-indexed line number (if parsed).
    pub line: Option<u32>,
    /// Severity (`error`, `warning`, `failure`).
    pub severity: String,
    /// Concise message.
    pub message: String,
}

/// Parse compiler/test output into structured diagnostics using `format` (`rustc`, `tsc`, `pytest`, `go`, `generic`).
#[must_use]
pub fn parse_diagnostics(format: &str, raw_output: &str) -> Vec<Diagnostic> {
    match format {
        "rustc" => parse_rustc(raw_output),
        "tsc" => parse_tsc(raw_output),
        "pytest" => parse_pytest(raw_output),
        "go" => parse_go(raw_output),
        _ => parse_generic(raw_output),
    }
}

/// Trim verification output to error-bearing lines + surrounding context, capped at `max_bytes`.
#[must_use]
pub fn trim_verify_output(raw_output: &str, max_bytes: usize) -> String {
    if raw_output.len() <= max_bytes {
        return raw_output.trim().to_string();
    }
    let lines: Vec<&str> = raw_output.lines().collect();
    let mut keep = vec![false; lines.len()];
    for (i, line) in lines.iter().enumerate() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("error")
            || lower.contains("failed")
            || lower.contains("panic")
            || lower.contains("assertion")
            || lower.starts_with("e   ")
            || lower.contains("undefined:")
        {
            let lo = i.saturating_sub(2);
            let hi = (i + 4).min(lines.len());
            for flag in &mut keep[lo..hi] {
                *flag = true;
            }
        }
    }

    let mut out = String::new();
    let mut omitted = 0usize;
    for (i, line) in lines.iter().enumerate() {
        if keep[i] {
            if omitted > 0 {
                out.push_str(&format!("… {omitted} lines omitted …\n"));
                omitted = 0;
            }
            if out.len() + line.len() + 64 > max_bytes {
                out.push_str("… (verification output capped) …\n");
                break;
            }
            out.push_str(line);
            out.push('\n');
        } else {
            omitted += 1;
        }
    }
    if out.is_empty() {
        // Fallback tail when no keyword matched.
        let tail_start = raw_output.len().saturating_sub(max_bytes);
        let mut s = tail_start;
        while s < raw_output.len() && !raw_output.is_char_boundary(s) {
            s += 1;
        }
        return raw_output[s..].trim().to_string();
    }
    if omitted > 0 {
        out.push_str(&format!("… {omitted} lines omitted …\n"));
    }
    out.trim().to_string()
}

fn parse_rustc(raw: &str) -> Vec<Diagnostic> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    let Some(re) = RE
        .get_or_init(|| {
            Regex::new(r"^([^\s:]+):(\d+):(?:\d+:)?\s*(error|warning)(?:\[[^\]]+\])?:\s*(.+)$").ok()
        })
        .as_ref()
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in raw.lines() {
        if let Some(c) = re.captures(line.trim()) {
            out.push(Diagnostic {
                file: Some(c[1].to_string()),
                line: c[2].parse().ok(),
                severity: c[3].to_string(),
                message: c[4].trim().to_string(),
            });
        }
        if out.len() >= 50 {
            break;
        }
    }
    if out.is_empty() {
        parse_generic(raw)
    } else {
        out
    }
}

fn parse_tsc(raw: &str) -> Vec<Diagnostic> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    let Some(re) = RE
        .get_or_init(|| {
            Regex::new(r"^([^\(]+)\((\d+),\d+\):\s*(error|warning)\s+TS\d+:\s*(.+)$").ok()
        })
        .as_ref()
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in raw.lines() {
        if let Some(c) = re.captures(line.trim()) {
            out.push(Diagnostic {
                file: Some(c[1].trim().to_string()),
                line: c[2].parse().ok(),
                severity: c[3].to_string(),
                message: c[4].trim().to_string(),
            });
        }
        if out.len() >= 50 {
            break;
        }
    }
    if out.is_empty() {
        parse_generic(raw)
    } else {
        out
    }
}

fn parse_pytest(raw: &str) -> Vec<Diagnostic> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    let Some(re) = RE
        .get_or_init(|| Regex::new(r"^(?:FAILED\s+)?([^\s:]+\.py):(\d+):?\s*(.*)$").ok())
        .as_ref()
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(c) = re.captures(trimmed) {
            let msg = c[3].trim();
            out.push(Diagnostic {
                file: Some(c[1].to_string()),
                line: c[2].parse().ok(),
                severity: "failure".to_string(),
                message: if msg.is_empty() {
                    trimmed.to_string()
                } else {
                    msg.to_string()
                },
            });
        } else if trimmed.starts_with("FAILED ") || trimmed.starts_with("E   ") {
            out.push(Diagnostic {
                file: None,
                line: None,
                severity: "failure".to_string(),
                message: trimmed.to_string(),
            });
        }
        if out.len() >= 50 {
            break;
        }
    }
    out
}

fn parse_go(raw: &str) -> Vec<Diagnostic> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    let Some(re) = RE
        .get_or_init(|| Regex::new(r"^([^\s:]+\.go):(\d+):(?:\d+:)?\s*(.+)$").ok())
        .as_ref()
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in raw.lines() {
        if let Some(c) = re.captures(line.trim()) {
            out.push(Diagnostic {
                file: Some(c[1].to_string()),
                line: c[2].parse().ok(),
                severity: "error".to_string(),
                message: c[3].trim().to_string(),
            });
        }
        if out.len() >= 50 {
            break;
        }
    }
    if out.is_empty() {
        parse_generic(raw)
    } else {
        out
    }
}

fn parse_generic(raw: &str) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("error") || lower.contains("failed") || lower.contains("panic") {
            out.push(Diagnostic {
                file: None,
                line: None,
                severity: "error".to_string(),
                message: line.trim().to_string(),
            });
            if out.len() >= 25 {
                break;
            }
        }
    }
    out
}
