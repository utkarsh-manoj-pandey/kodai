//! Secret redaction for logs, audit records, and error messages.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

/// Replacement token for redacted secrets.
pub const REDACTED_MARKER: &str = "[REDACTED]";

static SECRET_PATTERNS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    let patterns: &[(&str, &str)] = &[
        // OpenAI / Anthropic / Stripe-style keys (`sk-...`, `sk_live_...`, `rk_live_...`)
        (r"\bsk-[A-Za-z0-9_-]{16,}\b", REDACTED_MARKER),
        (
            r"\b(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{16,}\b",
            REDACTED_MARKER,
        ),
        // GitHub tokens
        (
            r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b",
            REDACTED_MARKER,
        ),
        // GitHub fine-grained PAT
        (r"\bgithub_pat_[A-Za-z0-9_]{20,}\b", REDACTED_MARKER),
        // Hugging Face tokens
        (r"\bhf_[A-Za-z0-9]{20,}\b", REDACTED_MARKER),
        // GitLab tokens
        (r"\bglpat-[A-Za-z0-9_-]{20,}\b", REDACTED_MARKER),
        // npm tokens
        (r"\bnpm_[A-Za-z0-9]{20,}\b", REDACTED_MARKER),
        // SendGrid tokens
        (
            r"\bSG\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{16,}\b",
            REDACTED_MARKER,
        ),
        // AWS Access Key ID
        (r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b", REDACTED_MARKER),
        // Google API key
        (r"\bAIza[0-9A-Za-z_-]{30,}\b", REDACTED_MARKER),
        // Slack tokens
        (r"\bxox[baprs]-[0-9A-Za-z-]{10,}\b", REDACTED_MARKER),
        // Standalone JWTs (header.payload.signature)
        (
            r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b",
            REDACTED_MARKER,
        ),
        // URL basic auth credentials (scheme://user:pass@host)
        (r"(?i)://[^/\s:@]+:[^/\s@]+@", "://[REDACTED]@"),
        // Authorization Bearer / Basic headers and tokens
        (
            r"(?i)\b(Authorization\s*:\s*(?:Bearer|Basic)\s+)[A-Za-z0-9._~+/=-]{8,}",
            "${1}[REDACTED]",
        ),
        (r"(?i)\bBearer\s+[A-Za-z0-9._~+/-]{16,}=*", REDACTED_MARKER),
        (r"(?i)\bBasic\s+[A-Za-z0-9+/]{12,}={0,2}", REDACTED_MARKER),
        // Hyphenated secret HTTP headers (`x-api-key`, `x-auth-token`, `client-secret`)
        (
            r#"(?i)((?:x-api-key|x-auth-token|x-access-token|client-secret)\s*[:=]\s*["']?)[^\s"',}\]]{8,}(["']?)"#,
            "${1}[REDACTED]${2}",
        ),
        // PEM private key blocks (complete or truncated at EOF)
        (
            r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|$)",
            REDACTED_MARKER,
        ),
        // Quoted key-value secret assignments (preserves JSON key structure and handles spaces)
        (
            r#"(?i)((?:^|[^A-Za-z0-9])["']?(?:[A-Z0-9_]*_)?(?:api[-_]?key|secret(?:[-_]?key)?|access[-_]?token|auth[-_]?token|token|password|passwd|database[-_]?url)["']?\s*[:=]\s*)(?:"[^"\r\n]{4,}"|'[^'\r\n]{4,}')"#,
            "${1}\"[REDACTED]\"",
        ),
        // Unquoted key-value secret assignments (preserves key prefix)
        (
            r#"(?i)((?:^|[^A-Za-z0-9])["']?(?:[A-Z0-9_]*_)?(?:api[-_]?key|secret(?:[-_]?key)?|access[-_]?token|auth[-_]?token|token|password|passwd|database[-_]?url)["']?\s*[:=]\s*)[A-Za-z0-9._~+/:@-]{8,}"#,
            "${1}[REDACTED]",
        ),
    ];
    patterns
        .iter()
        .filter_map(|(p, r)| Regex::new(p).ok().map(|re| (re, *r)))
        .collect()
});

/// Maximum bytes scanned by [`redact_secrets`] in a single call to bound regex work (2 MiB).
pub const MAX_REDACT_INPUT_BYTES: usize = 2 * 1024 * 1024;

/// Redact known secret patterns from `input`, replacing secret values with `[REDACTED]`.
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
    let mut out = Cow::Borrowed(slice);
    for (re, replacement) in SECRET_PATTERNS.iter() {
        if let Cow::Owned(next) = re.replace_all(&out, *replacement) {
            out = Cow::Owned(next);
        }
    }
    if input.len() > slice.len() {
        let mut owned = out.into_owned();
        owned.push_str("\n[TRUNCATED_BY_REDACTOR]");
        return owned;
    }
    out.into_owned()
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

    #[test]
    fn redacts_stripe_basic_headers_truncated_pem_quoted_passwords_and_preserves_json() {
        let cases = [
            ("sk_live_1234567890abcdef1234", "1234567890"),
            ("sk_test_1234567890abcdef1234", "1234567890"),
            ("rk_live_1234567890abcdef1234", "1234567890"),
            ("Authorization: Basic dXNlcjpzZWNyZXRwYXNz", "dXNlcjpzZWNy"),
            (
                "x-api-key: supersecretapikeyvalue",
                "supersecretapikeyvalue",
            ),
            ("x-auth-token: myauthtoken123456", "myauthtoken123456"),
            ("client-secret: superclientsecret", "superclientsecret"),
            (
                "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEAtrunc",
                "MIIEpAIBAAKCAQEAtrunc",
            ),
            ("password=\"correct horse battery staple\"", "correct horse"),
        ];
        for (input, secret) in cases {
            let redacted = redact_secrets(input);
            assert!(
                redacted.contains(REDACTED_MARKER) && !redacted.contains(secret),
                "expected '{input}' to redact '{secret}', got '{redacted}'"
            );
        }

        let json = r#"{"password": "my secret pass", "ok": true}"#;
        let redacted_json = redact_secrets(json);
        assert_eq!(redacted_json, r#"{"password": "[REDACTED]", "ok": true}"#);
    }
}
