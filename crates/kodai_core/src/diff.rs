use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct DiffHunk {
    pub old_start: usize,
    pub old_lines: usize,
    pub new_start: usize,
    pub new_lines: usize,
    pub lines: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct UnifiedDiffResult {
    pub filename: String,
    pub additions: usize,
    pub deletions: usize,
    pub diff_text: String,
    pub hunks: Vec<DiffHunk>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct EditResult {
    pub success: bool,
    pub original_content: String,
    pub modified_content: String,
    pub diff: Option<UnifiedDiffResult>,
    pub error: Option<String>,
}

/// Compute line-by-line unified diff between old_text and new_text
pub fn generate_unified_diff(
    old_text: &str,
    new_text: &str,
    filename: &str,
) -> UnifiedDiffResult {
    let old_lines: Vec<&str> = old_text.lines().collect();
    let new_lines: Vec<&str> = new_text.lines().collect();

    let mut diff_lines = Vec::new();
    diff_lines.push(format!("--- a/{}", filename));
    diff_lines.push(format!("+++ b/{}", filename));

    let mut additions = 0;
    let mut deletions = 0;

    // Use Myers diff or LCS for clean diffs
    let lcs = compute_lcs(&old_lines, &new_lines);
    let mut i = 0;
    let mut j = 0;
    let mut lcs_idx = 0;

    let mut raw_diff = Vec::new();

    while i < old_lines.len() || j < new_lines.len() {
        if lcs_idx < lcs.len() && i == lcs[lcs_idx].0 && j == lcs[lcs_idx].1 {
            raw_diff.push((' ', old_lines[i]));
            i += 1;
            j += 1;
            lcs_idx += 1;
        } else if i < old_lines.len() && (lcs_idx >= lcs.len() || i < lcs[lcs_idx].0) {
            raw_diff.push(('-', old_lines[i]));
            deletions += 1;
            i += 1;
        } else if j < new_lines.len() && (lcs_idx >= lcs.len() || j < lcs[lcs_idx].1) {
            raw_diff.push(('+', new_lines[j]));
            additions += 1;
            j += 1;
        }
    }

    // Build unified diff format with hunks
    let mut hunks = Vec::new();
    let mut hunk_lines = Vec::new();
    let old_start = 1;
    let new_start = 1;
    let mut old_count = 0;
    let mut new_count = 0;
    let mut in_hunk = false;

    for (action, line) in &raw_diff {
        match action {
            ' ' => {
                if in_hunk {
                    hunk_lines.push(format!(" {}", line));
                    old_count += 1;
                    new_count += 1;
                    if hunk_lines.len() > 60 {
                        hunks.push(DiffHunk {
                            old_start,
                            old_lines: old_count,
                            new_start,
                            new_lines: new_count,
                            lines: hunk_lines.clone(),
                        });
                        hunk_lines.clear();
                        in_hunk = false;
                    }
                }
            }
            '-' => {
                in_hunk = true;
                hunk_lines.push(format!("-{}", line));
                old_count += 1;
            }
            '+' => {
                in_hunk = true;
                hunk_lines.push(format!("+{}", line));
                new_count += 1;
            }
            _ => {}
        }
    }

    if !hunk_lines.is_empty() {
        hunks.push(DiffHunk {
            old_start,
            old_lines: old_count,
            new_start,
            new_lines: new_count,
            lines: hunk_lines,
        });
    }

    // Format diff text
    for (action, line) in raw_diff {
        diff_lines.push(format!("{}{}", action, line));
    }

    UnifiedDiffResult {
        filename: filename.to_string(),
        additions,
        deletions,
        diff_text: diff_lines.join("\n"),
        hunks,
    }
}

fn compute_lcs(a: &[&str], b: &[&str]) -> Vec<(usize, usize)> {
    let m = a.len();
    let n = b.len();
    // Cap memory usage on huge files
    if m * n > 10_000_000 {
        return Vec::new();
    }

    let mut dp = vec![vec![0u32; n + 1]; m + 1];

    for i in 0..m {
        for j in 0..n {
            if a[i] == b[j] {
                dp[i + 1][j + 1] = dp[i][j] + 1;
            } else {
                dp[i + 1][j + 1] = dp[i + 1][j].max(dp[i][j + 1]);
            }
        }
    }

    let mut i = m;
    let mut j = n;
    let mut matches = Vec::new();

    while i > 0 && j > 0 {
        if a[i - 1] == b[j - 1] {
            matches.push((i - 1, j - 1));
            i -= 1;
            j -= 1;
        } else if dp[i - 1][j] >= dp[i][j - 1] {
            i -= 1;
        } else {
            j -= 1;
        }
    }

    matches.reverse();
    matches
}

/// Surgical replacement of target with replacement string in content
pub fn apply_surgical_edit(
    original_content: &str,
    target: &str,
    replacement: &str,
    filename: &str,
) -> EditResult {
    // 1. Exact match check
    let matches_count = original_content.matches(target).count();

    if matches_count == 1 {
        let modified = original_content.replacen(target, replacement, 1);
        let diff = generate_unified_diff(original_content, &modified, filename);
        return EditResult {
            success: true,
            original_content: original_content.to_string(),
            modified_content: modified,
            diff: Some(diff),
            error: None,
        };
    }

    if matches_count > 1 {
        return EditResult {
            success: false,
            original_content: original_content.to_string(),
            modified_content: original_content.to_string(),
            diff: None,
            error: Some(format!(
                "Target substring occurs {} times in file. Provide more surrounding context lines to make it unique.",
                matches_count
            )),
        };
    }

    // 2. Fallback: Trimmed line matching
    let target_lines: Vec<&str> = target.lines().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
    if target_lines.is_empty() {
        return EditResult {
            success: false,
            original_content: original_content.to_string(),
            modified_content: original_content.to_string(),
            diff: None,
            error: Some("Target string is empty.".to_string()),
        };
    }

    let orig_lines: Vec<&str> = original_content.lines().collect();
    let mut found_start = None;

    for i in 0..orig_lines.len() {
        if i + target_lines.len() <= orig_lines.len() {
            let matches_all = target_lines
                .iter()
                .enumerate()
                .all(|(idx, t_line)| orig_lines[i + idx].trim() == *t_line);

            if matches_all {
                if found_start.is_some() {
                    return EditResult {
                        success: false,
                        original_content: original_content.to_string(),
                        modified_content: original_content.to_string(),
                        diff: None,
                        error: Some("Multiple fuzzy matches found. Specify exact indentation or more context.".to_string()),
                    };
                }
                found_start = Some(i);
            }
        }
    }

    if let Some(start_idx) = found_start {
        let end_idx = start_idx + target_lines.len();
        let mut new_lines = Vec::new();
        new_lines.extend_from_slice(&orig_lines[..start_idx]);
        new_lines.push(replacement);
        new_lines.extend_from_slice(&orig_lines[end_idx..]);

        let modified = new_lines.join("\n");
        let diff = generate_unified_diff(original_content, &modified, filename);
        return EditResult {
            success: true,
            original_content: original_content.to_string(),
            modified_content: modified,
            diff: Some(diff),
            error: None,
        };
    }

    EditResult {
        success: false,
        original_content: original_content.to_string(),
        modified_content: original_content.to_string(),
        diff: None,
        error: Some("Target string not found in target file.".to_string()),
    }
}
