//! Deterministic and model-backed conversation compaction plus smart error-preserving truncation.

use std::time::Duration;

use futures_util::StreamExt;
use kodai_providers::{
    estimate_tokens, CompletionRequest, LlmProvider, Message, Role, StreamEvent,
};

use crate::budget::trim_to_token_cap;

/// Timeout for model-backed compaction requests before falling back to deterministic mode.
const COMPACT_MODEL_TIMEOUT: Duration = Duration::from_secs(30);

/// Smart truncation keeping head, tail, and error-bearing lines with explicit omission counts.
///
/// Guarantees the returned string byte length is strictly `<= max_bytes`.
#[must_use]
pub fn smart_truncate(input: &str, max_bytes: usize) -> (String, bool) {
    if input.len() <= max_bytes {
        return (input.to_string(), false);
    }
    if max_bytes == 0 {
        return (String::new(), true);
    }
    let lines: Vec<&str> = input.lines().collect();
    if lines.len() <= 12 {
        let marker = format!("\n… (truncated to {max_bytes} bytes) …");
        if max_bytes <= marker.len() {
            return (truncate_bytes_utf8(input, max_bytes).to_string(), true);
        }
        let budget = max_bytes - marker.len();
        let prefix = truncate_bytes_utf8(input, budget);
        return (format!("{prefix}{marker}"), true);
    }

    let head_count = 8.min(lines.len());
    let tail_start = lines.len().saturating_sub(8);
    let mut keep = vec![false; lines.len()];
    for item in keep.iter_mut().take(head_count) {
        *item = true;
    }
    for item in keep.iter_mut().skip(tail_start) {
        *item = true;
    }

    // Mark error-bearing lines + 2 lines of surrounding context.
    let mut error_budget = max_bytes / 2;
    for (i, line) in lines.iter().enumerate() {
        if is_error_line(line) {
            let lo = i.saturating_sub(1);
            let hi = (i + 2).min(lines.len());
            for j in lo..hi {
                if !keep[j] {
                    let cost = lines[j].len() + 1;
                    if cost <= error_budget {
                        keep[j] = true;
                        error_budget -= cost;
                    }
                }
            }
        }
    }

    let mut out = String::new();
    let mut omitted = 0usize;
    let tail_reserve = max_bytes / 3;
    for (i, line) in lines.iter().enumerate() {
        if keep[i] {
            if omitted > 0 {
                let marker = format!("… {omitted} lines omitted …\n");
                if out.len() + marker.len() > max_bytes {
                    break;
                }
                out.push_str(&marker);
                omitted = 0;
            }
            let cap = if i < tail_start {
                max_bytes.saturating_sub(tail_reserve + 64)
            } else {
                max_bytes.saturating_sub(32)
            };
            if out.len() + line.len() > cap && i < tail_start {
                omitted += 1;
                continue;
            }
            if out.len() >= max_bytes {
                break;
            }
            let avail = max_bytes.saturating_sub(out.len());
            if line.len() + 1 > avail {
                let ellipsis = "…";
                let slice_budget = avail.saturating_sub(ellipsis.len());
                if slice_budget > 0 {
                    out.push_str(truncate_bytes_utf8(line, slice_budget));
                    out.push_str(ellipsis);
                }
                break;
            }
            out.push_str(line);
            out.push('\n');
        } else {
            omitted += 1;
        }
    }
    if omitted > 0 {
        let marker = format!("… {omitted} lines omitted …");
        if out.len() + marker.len() <= max_bytes {
            out.push_str(&marker);
        }
    }

    let trimmed = out.trim_end();
    if trimmed.len() <= max_bytes {
        (trimmed.to_string(), true)
    } else {
        (truncate_bytes_utf8(trimmed, max_bytes).to_string(), true)
    }
}

fn truncate_bytes_utf8(s: &str, max_bytes: usize) -> &str {
    let mut end = max_bytes.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn is_error_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("error")
        || lower.contains("failed")
        || lower.contains("panic")
        || lower.contains("exception")
        || lower.contains("traceback")
        || lower.contains("cannot find")
        || lower.contains("syntaxerror")
}

/// Deterministic fallback compaction: preserves `goal` and `plan` verbatim, keeps decisions,
/// constraints, unresolved errors, and one-line summaries of older tool results.
#[must_use]
pub fn compact_deterministic(
    messages: &[Message],
    goal_verbatim: &str,
    plan_verbatim: Option<&str>,
    target_tokens: usize,
) -> String {
    let mut bullets: Vec<String> = Vec::new();
    bullets.push(format!("GOAL: {}", goal_verbatim.trim()));
    if let Some(plan) = plan_verbatim {
        bullets.push(format!("PLAN: {}", plan.trim()));
    }

    let mut notes = Vec::new();
    for msg in messages {
        match msg.role {
            Role::Tool => {
                let first_line = msg
                    .content
                    .lines()
                    .find(|l| !l.trim().is_empty() && !l.trim().starts_with("<untrusted_data"))
                    .unwrap_or("(empty output)")
                    .trim();
                let short: String = first_line.chars().take(120).collect();
                let is_err = is_error_line(&msg.content);
                if is_err {
                    notes.push(format!("- [unresolved] {short}"));
                } else {
                    notes.push(format!("- [tool] {short}"));
                }
            }
            Role::Assistant => {
                if let Some(calls) = &msg.tool_calls {
                    for c in calls {
                        notes.push(format!(
                            "- [action] {}({})",
                            c.name,
                            truncate_chars(&c.arguments_json, 80)
                        ));
                    }
                } else if !msg.content.trim().is_empty() {
                    notes.push(format!(
                        "- [decision] {}",
                        truncate_chars(msg.content.trim(), 120)
                    ));
                }
            }
            Role::User | Role::System => {}
        }
    }

    // Keep most recent notes within budget while keeping GOAL/PLAN verbatim.
    let header = bullets.join("\n");
    let header_tokens = estimate_tokens(&header).tokens;
    let remaining = target_tokens.saturating_sub(header_tokens + 8);
    let mut kept_rev = Vec::new();
    let mut used = 0usize;
    for note in notes.into_iter().rev() {
        let t = estimate_tokens(&note).tokens + 1;
        if used + t > remaining {
            break;
        }
        used += t;
        kept_rev.push(note);
    }
    kept_rev.reverse();
    if kept_rev.is_empty() {
        header
    } else {
        format!("{header}\nNOTES:\n{}", kept_rev.join("\n"))
    }
}

/// Compact old turns using `provider` with the §11 prompt, falling back cleanly to
/// [`compact_deterministic`] on any provider error, timeout, or empty output.
pub async fn compact_with_model(
    provider: &dyn LlmProvider,
    messages: &[Message],
    goal_verbatim: &str,
    plan_verbatim: Option<&str>,
    target_tokens: usize,
) -> String {
    let fallback = compact_deterministic(messages, goal_verbatim, plan_verbatim, target_tokens);
    let mut header = format!("GOAL: {}\n", goal_verbatim.trim());
    if let Some(plan) = plan_verbatim {
        header.push_str(&format!("PLAN: {}\n", plan.trim()));
    }
    let header_tokens = estimate_tokens(&header).tokens;
    let body_budget = target_tokens.saturating_sub(header_tokens + 4);
    if body_budget == 0 {
        return fallback;
    }

    let prompt = format!(
        "Summarize the conversation so far for yourself, in under {body_budget} tokens.\n\
         Keep: the goal, decisions made, constraints discovered, files changed (with one line each), unresolved errors, next steps.\n\
         Drop: chit-chat, repeated tool output, abandoned approaches (mention in one line if they failed).\n\
         Reply with plain text bullets only.\n\n\
         DRAFT NOTES:\n{fallback}"
    );
    let req = CompletionRequest {
        messages: vec![Message::text(Role::User, prompt)],
        max_tokens: (body_budget as u32).clamp(64, 512),
        temperature: 0.0,
        ..CompletionRequest::default()
    };

    let result = tokio::time::timeout(COMPACT_MODEL_TIMEOUT, async {
        let mut stream = provider.complete(req).await.ok()?;
        let mut summary = String::new();
        while let Some(ev) = stream.next().await {
            match ev {
                Ok(StreamEvent::TextDelta(t)) => summary.push_str(&t),
                Ok(StreamEvent::Done { .. }) => break,
                Err(_) | Ok(StreamEvent::Error(_)) => return None,
                Ok(_) => {}
            }
        }
        Some(summary)
    })
    .await;

    let Some(Some(summary)) = result.ok() else {
        return fallback;
    };
    let trimmed = summary.trim();
    if trimmed.is_empty() {
        fallback
    } else {
        format!("{header}{}", trim_to_token_cap(trimmed, body_budget))
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    let single_line = s.replace('\n', " ");
    let mut out = String::new();
    for (i, ch) in single_line.chars().enumerate() {
        if i >= max {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}
