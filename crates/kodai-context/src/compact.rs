//! Deterministic and model-backed conversation compaction plus smart error-preserving truncation.

use futures_util::StreamExt;
use kodai_providers::{
    estimate_tokens, CompletionRequest, LlmProvider, Message, Role, StreamEvent,
};

use crate::budget::trim_to_token_cap;

/// Smart truncation keeping head, tail, and error-bearing lines with explicit omission counts.
#[must_use]
pub fn smart_truncate(input: &str, max_bytes: usize) -> (String, bool) {
    if input.len() <= max_bytes {
        return (input.to_string(), false);
    }
    let lines: Vec<&str> = input.lines().collect();
    if lines.len() <= 12 {
        let mut end = max_bytes.min(input.len());
        while end > 0 && !input.is_char_boundary(end) {
            end -= 1;
        }
        return (
            format!("{}\n… (truncated to {max_bytes} bytes) …", &input[..end]),
            true,
        );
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
                out.push_str(&format!("… {omitted} lines omitted …\n"));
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
            let avail = max_bytes.saturating_sub(out.len() + 1);
            if line.len() > avail {
                let mut end = avail;
                while end > 0 && !line.is_char_boundary(end) {
                    end -= 1;
                }
                out.push_str(&line[..end]);
                out.push('…');
                out.push('\n');
                break;
            }
            out.push_str(line);
            out.push('\n');
        } else {
            omitted += 1;
        }
    }
    if omitted > 0 {
        out.push_str(&format!("… {omitted} lines omitted …\n"));
    }

    (out.trim_end().to_string(), true)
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
/// [`compact_deterministic`] on any provider error or empty output.
pub async fn compact_with_model(
    provider: &dyn LlmProvider,
    messages: &[Message],
    goal_verbatim: &str,
    plan_verbatim: Option<&str>,
    target_tokens: usize,
) -> String {
    let fallback = compact_deterministic(messages, goal_verbatim, plan_verbatim, target_tokens);
    let prompt = format!(
        "Summarize the conversation so far for yourself, in under {target_tokens} tokens.\n\
         Keep: the goal, decisions made, constraints discovered, files changed (with one line each), unresolved errors, next steps.\n\
         Drop: chit-chat, repeated tool output, abandoned approaches (mention in one line if they failed).\n\
         Reply with plain text bullets only.\n\n\
         DRAFT NOTES:\n{fallback}"
    );
    let req = CompletionRequest {
        messages: vec![Message::text(Role::User, prompt)],
        max_tokens: (target_tokens as u32).clamp(64, 512),
        temperature: 0.0,
        ..CompletionRequest::default()
    };
    let Ok(mut stream) = provider.complete(req).await else {
        return fallback;
    };
    let mut summary = String::new();
    while let Some(ev) = stream.next().await {
        match ev {
            Ok(StreamEvent::TextDelta(t)) => summary.push_str(&t),
            Ok(StreamEvent::Done { .. }) => break,
            Err(_) | Ok(StreamEvent::Error(_)) => return fallback,
            Ok(_) => {}
        }
    }
    let trimmed = summary.trim();
    if trimmed.is_empty() {
        fallback
    } else {
        let mut combined = format!("GOAL: {}\n", goal_verbatim.trim());
        if let Some(plan) = plan_verbatim {
            combined.push_str(&format!("PLAN: {}\n", plan.trim()));
        }
        combined.push_str(&trim_to_token_cap(
            trimmed,
            target_tokens.saturating_sub(32),
        ));
        combined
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
