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
        // Hugging Face tokens
        r"\bhf_[A-Za-z0-9]{20,}\b",
        // GitLab tokens
        r"\bglpat-[A-Za-z0-9_-]{20,}\b",
        // npm tokens
        r"\bnpm_[A-Za-z0-9]{20,}\b",
        // SendGrid tokens
        r"\bSG\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{16,}\b",
        // AWS Access Key ID
        r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b",
        // Google API key
        r"\bAIza[0-9A-Za-z_-]{30,}\b",
        // Slack tokens
        r"\bxox[baprs]-[0-9A-Za-z-]{10,}\b",
        // Standalone JWTs (header.payload.signature)
        r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b",
        // URL basic auth credentials (scheme://user:pass@host)
        r#"(?i)://[^/\s:@]+:[^/\s@]+@"#,
        // Bearer / Authorization tokens
        r"(?i)\bBearer\s+[A-Za-z0-9._~+/-]{16,}=*",
        // PEM private key blocks
        r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
        // Key-value secret assignments (including prefixed env names like OPENAI_API_KEY=...)
        r#"(?i)(?:^|[^A-Za-z0-9])(?:[A-Z0-9_]*_)?(?:api_?key|secret(?:_key)?|access_token|auth_token|token|password|passwd|database_url)\s*[:=]\s*["']?[A-Za-z0-9._~+/:@-]{8,}["']?"#,
    ];
    patterns
        .into_iter()
        .filter_map(|p| Regex::new(p).ok())
        .collect()
});

/// Maximum bytes scanned by [`redact_secrets`] in a single call to bound regex work (2 MiB).
pub const MAX_REDACT_INPUT_BYTES: usize = 2 * 1024 * 1024;

/// Redact known secret patterns from `input`, replacing them with `[REDACTED]`.
#[must_use]
pub fn redact_secrets(input: &str) -> String {
    let slice = if input.len() > MAX_REDACT_INPUT_BYTES {
        let mut end = MAX_REDACT_INPUT_BYTES;
        while end > 0 && !input.is_char_boundary(end) {
            end -= 1;
        }
        &input[..end]
    } else {
        input
    };
    let mut out = slice.to_string();
    for re in SECRET_PATTERNS.iter() {
        out = re.replace_all(&out, REDACTED_MARKER).into_owned();
    }
    if input.len() > slice.len() {
        out.push_str("\n[TRUNCATED_BY_REDACTOR]");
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

    #[test]
    fn redacts_prefixed_env_secrets_hf_gitlab_jwt_and_url_creds() {
        let cases = [
            "OPENAI_API_KEY=sk-proj-abc1234567890xyz",
            "GITHUB_TOKEN=ghp_1234567890abcdefghijklmnop",
            "DATABASE_URL=postgres://alice:supersecret@db.local/app",
            "token hf_1234567890abcdefghijklmno",
            "glpat-1234567890abcdefghij",
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U",
        ];
        for sample in cases {
            let redacted = redact_secrets(sample);
            assert!(
                redacted.contains(REDACTED_MARKER),
                "expected redaction for '{sample}', got '{redacted}'"
            );
            assert!(!redacted.contains("supersecret"));
            assert!(!redacted.contains("dozjgNryP4J3"));
        }
    }
}
