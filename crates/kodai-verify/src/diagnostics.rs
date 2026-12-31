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

/// Strip ANSI CSI escape sequences so diagnostic regexes and truncation stay clean.
#[must_use]
pub fn strip_ansi_escapes(input: &str) -> String {
    static ANSI_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let Some(re) = ANSI_RE
        .get_or_init(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").ok())
        .as_ref()
    else {
        return input.to_string();
    };
    if !input.contains('\x1b') {
        return input.to_string();
    }
    re.replace_all(input, "").into_owned()
}

/// Parse compiler/test output into structured diagnostics using `format` (`rustc`, `tsc`, `pytest`, `go`, `generic`).
#[must_use]
pub fn parse_diagnostics(format: &str, raw_output: &str) -> Vec<Diagnostic> {
    let cleaned = strip_ansi_escapes(raw_output);
    match format {
        "rustc" => parse_rustc(&cleaned),
        "tsc" => parse_tsc(&cleaned),
        "pytest" => parse_pytest(&cleaned),
        "go" => parse_go(&cleaned),
        _ => parse_generic(&cleaned),
    }
}

/// Trim verification output to error-bearing lines + surrounding context, capped at `max_bytes`.
#[must_use]
pub fn trim_verify_output(raw_output: &str, max_bytes: usize) -> String {
    let cleaned = strip_ansi_escapes(raw_output);
    let trimmed_all = cleaned.trim();
    if trimmed_all.len() <= max_bytes {
        return trimmed_all.to_string();
    }
    if max_bytes == 0 {
        return String::new();
    }
    let lines: Vec<&str> = cleaned.lines().collect();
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
    let mut wrote_content = false;
    for (i, line) in lines.iter().enumerate() {
        if keep[i] {
            if omitted > 0 {
                let marker = format!("… {omitted} lines omitted …\n");
                if out.len() + marker.len() < max_bytes {
                    out.push_str(&marker);
                }
                omitted = 0;
            }
            let cap_note = "… (verification output capped) …";
            if out.len() + line.len() + 1 > max_bytes {
                // Always preserve content from an overlong single error line instead of emitting only markers.
                if !wrote_content {
                    let suffix = "…";
                    let avail = max_bytes.saturating_sub(suffix.len());
                    out.push_str(truncate_utf8(line, avail));
                    if avail < line.len() && max_bytes >= suffix.len() {
                        out.push_str(suffix);
                    }
                    wrote_content = true;
                } else if out.len() + cap_note.len() < max_bytes {
                    out.push_str(cap_note);
                }
                break;
            }
            out.push_str(line);
            out.push('\n');
            wrote_content = true;
        } else {
            omitted += 1;
        }
    }
    if !wrote_content {
        // Fallback tail when no keyword matched.
        let tail_start = cleaned.len().saturating_sub(max_bytes);
        let mut s = tail_start;
        while s < cleaned.len() && !cleaned.is_char_boundary(s) {
            s += 1;
        }
        return cleaned[s..].trim().to_string();
    }
    if omitted > 0 {
        let marker = format!("… {omitted} lines omitted …");
        if out.len() + marker.len() <= max_bytes {
            out.push_str(&marker);
        }
    }
    let final_trimmed = out.trim();
    if final_trimmed.len() <= max_bytes {
        final_trimmed.to_string()
    } else {
        truncate_utf8(final_trimmed, max_bytes).to_string()
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    let mut end = max_bytes.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn parse_rustc(raw: &str) -> Vec<Diagnostic> {
    static SHORT_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static HEADER_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static ARROW_RE: OnceLock<Option<Regex>> = OnceLock::new();

    let short_re = SHORT_RE
        .get_or_init(|| {
            Regex::new(r"^([^\s:]+):(\d+):(?:\d+:)?\s*(error|warning)(?:\[[^\]]+\])?:\s*(.+)$").ok()
        })
        .as_ref();
    let header_re = HEADER_RE
        .get_or_init(|| Regex::new(r"^(error|warning)(?:\[[^\]]+\])?:\s*(.+)$").ok())
        .as_ref();
    let arrow_re = ARROW_RE
        .get_or_init(|| Regex::new(r"^-->\s+([^\s:]+):(\d+)(?::\d+)?$").ok())
        .as_ref();

    let mut out = Vec::new();
    let mut pending: Option<(String, String)> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(re) = short_re {
            if let Some(c) = re.captures(trimmed) {
                if let Some((sev, msg)) = pending.take() {
                    out.push(Diagnostic {
                        file: None,
                        line: None,
                        severity: sev,
                        message: msg,
                    });
                }
                out.push(Diagnostic {
                    file: Some(c[1].to_string()),
                    line: c[2].parse().ok(),
                    severity: c[3].to_string(),
                    message: c[4].trim().to_string(),
                });
                if out.len() >= 50 {
                    break;
                }
                continue;
            }
        }
        if let Some(re) = arrow_re {
            if let Some(c) = re.captures(trimmed) {
                if let Some((sev, msg)) = pending.take() {
                    out.push(Diagnostic {
                        file: Some(c[1].to_string()),
                        line: c[2].parse().ok(),
                        severity: sev,
                        message: msg,
                    });
                    if out.len() >= 50 {
                        break;
                    }
                    continue;
                }
            }
        }
        if let Some(re) = header_re {
            if let Some(c) = re.captures(trimmed) {
                if let Some((sev, msg)) = pending.take() {
                    // Skip summary lines like "could not compile ..." only if unattached? Keep real errors.
                    if !msg.starts_with("aborting due to") {
                        out.push(Diagnostic {
                            file: None,
                            line: None,
                            severity: sev,
                            message: msg,
                        });
                    }
                }
                pending = Some((c[1].to_string(), c[2].trim().to_string()));
                if out.len() >= 50 {
                    break;
                }
            }
        }
    }
    if out.len() < 50 {
        if let Some((sev, msg)) = pending.take() {
            if !msg.starts_with("aborting due to") {
                out.push(Diagnostic {
                    file: None,
                    line: None,
                    severity: sev,
                    message: msg,
                });
            }
        }
    }
    if out.is_empty() {
        parse_generic(raw)
    } else {
        out
    }
}

fn parse_tsc(raw: &str) -> Vec<Diagnostic> {
    static PLAIN_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static PRETTY_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let plain_re = PLAIN_RE
        .get_or_init(|| {
            Regex::new(r"^([^\(]+)\((\d+),\d+\):\s*(error|warning)\s+TS\d+:\s*(.+)$").ok()
        })
        .as_ref();
    let pretty_re = PRETTY_RE
        .get_or_init(|| {
            Regex::new(r"^([^\s:]+):(\d+):\d+\s+-\s+(error|warning)\s+TS\d+:\s*(.+)$").ok()
        })
        .as_ref();
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(c) = plain_re.and_then(|re| re.captures(trimmed)) {
            out.push(Diagnostic {
                file: Some(c[1].trim().to_string()),
                line: c[2].parse().ok(),
                severity: c[3].to_string(),
                message: c[4].trim().to_string(),
            });
        } else if let Some(c) = pretty_re.and_then(|re| re.captures(trimmed)) {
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
    static FAILED_LOC_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static TB_LOC_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let failed_loc_re = FAILED_LOC_RE
        .get_or_init(|| Regex::new(r"^(?:FAILED|ERROR)\s+([^\s:]+\.py):(\d+)(?::\s*(.*))?$").ok())
        .as_ref();
    let tb_loc_re = TB_LOC_RE
        .get_or_init(|| Regex::new(r"^([^\s:]+\.py):(\d+):\s+(\S.*)$").ok())
        .as_ref();

    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(c) = failed_loc_re.and_then(|re| re.captures(trimmed)) {
            let msg = c.get(3).map_or("", |m| m.as_str()).trim();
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
        } else if let Some(c) = tb_loc_re.and_then(|re| re.captures(trimmed)) {
            let msg = c[3].trim();
            out.push(Diagnostic {
                file: Some(c[1].to_string()),
                line: c[2].parse().ok(),
                severity: "failure".to_string(),
                message: msg.to_string(),
            });
        } else if trimmed.starts_with("FAILED ")
            || trimmed.starts_with("ERROR ")
            || trimmed.starts_with("E   ")
        {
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
