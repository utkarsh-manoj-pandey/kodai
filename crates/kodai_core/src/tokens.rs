use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ContextBudget {
    pub max_tokens: usize,
    pub current_tokens: usize,
    pub available_tokens: usize,
    pub is_near_limit: bool,
}

/// Fast approximate BPE token counter (~3.7 chars per token for code & English text)
pub fn count_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }

    let mut count = 0;
    let mut in_word = false;
    let mut punc_count = 0;

    for ch in text.chars() {
        if ch.is_whitespace() {
            if in_word {
                count += 1;
                in_word = false;
            }
        } else if ch.is_alphanumeric() || ch == '_' {
            in_word = true;
        } else {
            // Punctuation or special symbols (frequent in code)
            punc_count += 1;
            if in_word {
                count += 1;
                in_word = false;
            }
        }
    }
    if in_word {
        count += 1;
    }

    // Heuristic blended with character count
    let char_heuristic = (text.len() as f64 / 3.75).ceil() as usize;
    let word_heuristic = count + punc_count;

    // Return the max of both heuristics for conservative budgeting
    char_heuristic.max(word_heuristic).max(1)
}

pub fn check_context_budget(current_text: &str, max_tokens: usize) -> ContextBudget {
    let current_tokens = count_tokens(current_text);
    let available_tokens = max_tokens.saturating_sub(current_tokens);
    let is_near_limit = current_tokens as f64 > (max_tokens as f64 * 0.85);

    ContextBudget {
        max_tokens,
        current_tokens,
        available_tokens,
        is_near_limit,
    }
}
