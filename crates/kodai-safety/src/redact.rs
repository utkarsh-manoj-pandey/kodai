//! Secret redaction for logs, audit records, and error messages.

use std::sync::LazyLock;

use regex::Regex;

/// Replacement token for redacted secrets.
pub const REDACTED_MARKER: &str = "[REDACTED]";

static SECRET_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    let patterns = [
        // OpenAI / Anthropic / Stripe-style keys
        r"\bsk-[A-Za-z0-9_-]{16,}\b",
        // GitHub tokens
        r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b",
        // GitHub fine-grained PAT
        r"\bgithub_pat_[A-Za-z0-9_]{20,}\b",
        // AWS Access Key ID
        r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b",
        // Google API key
        r"\bAIza[0-9A-Za-z_-]{30,}\b",
        // Slack tokens
        r"\bxox[baprs]-[0-9A-Za-z-]{10,}\b",
        // Bearer / Authorization tokens
        r"(?i)\bBearer\s+[A-Za-z0-9._~+/-]{16,}=*",
        // PEM private key blocks
        r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
        // Key-value secret assignments (api_key=..., token: "...", password=...)
        r#"(?i)\b(?:api_key|apikey|secret_key|access_token|auth_token|password|passwd)\s*[:=]\s*["']?[A-Za-z0-9._~+/-]{8,}["']?"#,
    ];
    patterns
        .into_iter()
        .filter_map(|p| Regex::new(p).ok())
        .collect()
});

/// Redact known secret patterns from `input`, replacing them with `[REDACTED]`.
#[must_use]
pub fn redact_secrets(input: &str) -> String {
    let mut out = input.to_string();
    for re in SECRET_PATTERNS.iter() {
        out = re.replace_all(&out, REDACTED_MARKER).into_owned();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_common_api_keys_and_bearer_tokens() {
        let sample = "Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.abc.def \
                      and key sk-proj-1234567890abcdef1234 and aws AKIAIOSFODNN7EXAMPLE";
        let redacted = redact_secrets(sample);
        assert!(!redacted.contains("eyJhbGci"));
        assert!(!redacted.contains("sk-proj-1234567890"));
        assert!(!redacted.contains("AKIAIOSFODNN7EXAMPLE"));
        assert!(redacted.contains(REDACTED_MARKER));
    }

    #[test]
    fn preserves_non_secret_text() {
        let safe = "cargo test --workspace passed with 42 tests";
        assert_eq!(redact_secrets(safe), safe);
    }
}
