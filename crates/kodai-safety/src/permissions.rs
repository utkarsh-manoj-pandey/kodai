//! Permission engine, rule DSL, autonomy modes, project approval persistence,
//! and untrusted-content taint tracking.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

use globset::{GlobBuilder, GlobMatcher};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Maximum persisted approvals file size accepted on load (256 KiB).
const MAX_APPROVALS_FILE_BYTES: u64 = 256 * 1024;
/// Maximum persisted approval rules accepted on load.
const MAX_APPROVALS_RULES: usize = 256;

/// Autonomy mode governing default rule bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutonomyMode {
    /// Read-only planning: all mutating/exec actions denied.
    Plan,
    /// Ask before mutating/exec actions (default).
    #[default]
    Ask,
    /// Allow safe/allow-listed actions; ask for risky classes.
    Auto,
}

/// Rule decision in TOML.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleDecision {
    /// Allow without prompting.
    Allow,
    /// Prompt the user for confirmation.
    Ask,
    /// Deny unconditionally.
    Deny,
}

/// Approval persistence scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleScope {
    /// Single invocation only.
    Once,
    /// Current session only.
    Session,
    /// Persisted in `.kodai/approvals.toml` with exact rule text + hash.
    Project,
    /// Global user config.
    Global,
}

/// Sensitive action categories affected by [`TaintState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SensitiveClass {
    /// Normal read-only workspace access.
    None,
    /// Outbound network request.
    Network,
    /// Shell command with side effects.
    ShellSideEffect,
    /// File write outside the declared plan.
    WriteOutsidePlan,
    /// Reading potential secret/credential files.
    SecretRead,
}

/// Runtime taint tracking for untrusted external content.
#[derive(Debug, Clone, Default)]
pub struct TaintState {
    tainted: bool,
    sources: Vec<String>,
}

impl TaintState {
    /// Create a clean (untainted) state.
    #[must_use]
    pub fn clean() -> Self {
        Self::default()
    }

    /// Mark context as tainted by an untrusted source (e.g. `web:...`, `mcp:...`).
    pub fn mark_tainted(&mut self, source: impl Into<String>) {
        self.tainted = true;
        if self.sources.len() < 32 {
            self.sources.push(source.into());
        }
    }

    /// Whether context is currently tainted.
    #[must_use]
    pub fn is_tainted(&self) -> bool {
        self.tainted
    }

    /// Recorded untrusted sources.
    #[must_use]
    pub fn sources(&self) -> &[String] {
        &self.sources
    }

    /// Clear taint after explicit user confirmation for the tainted step.
    pub fn clear_on_user_confirmation(&mut self) {
        self.tainted = false;
        self.sources.clear();
    }
}

/// A single permission rule parsed from TOML (`[[permissions.rules]]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionRule {
    /// Tool name (e.g. `"shell"`, `"write_file"`, `"edit"`).
    pub tool: String,
    /// Exact `argv[0]` match (for shell/exec).
    #[serde(default)]
    pub argv0: Option<String>,
    /// Match any `argv[0]` in this list.
    #[serde(default)]
    pub any_of_argv0: Vec<String>,
    /// Required `argv[1..]` prefix.
    #[serde(default)]
    pub args_prefix: Vec<String>,
    /// Glob pattern for target path.
    #[serde(default)]
    pub path_glob: Option<String>,
    /// Decision (`allow` | `ask` | `deny`).
    pub decision: RuleDecision,
    /// Optional human-readable reason.
    #[serde(default)]
    pub reason: Option<String>,
}

impl PermissionRule {
    /// Specificity score (higher = more specific).
    #[must_use]
    pub fn specificity(&self) -> u32 {
        let mut score = 1u32; // tool match
        if self.argv0.is_some() || !self.any_of_argv0.is_empty() {
            score = score.saturating_add(10);
        }
        let prefix_score = (self.args_prefix.len() as u32).saturating_mul(4);
        score = score.saturating_add(prefix_score);
        if self.path_glob.is_some() {
            score = score.saturating_add(8);
        }
        score
    }

    fn matches(&self, req: &ActionRequest, compiled_glob: Option<&GlobMatcher>) -> bool {
        if self.tool != "*" && self.tool != req.tool {
            return false;
        }
        if let Some(ref expected_argv0) = self.argv0 {
            let Some(ref actual) = req.argv0 else {
                return false;
            };
            if normalize_argv0(actual) != normalize_argv0(expected_argv0) {
                return false;
            }
        }
        if !self.any_of_argv0.is_empty() {
            let Some(ref actual) = req.argv0 else {
                return false;
            };
            let norm_actual = normalize_argv0(actual);
            if !self
                .any_of_argv0
                .iter()
                .any(|a| normalize_argv0(a) == norm_actual)
            {
                return false;
            }
        }
        if !self.args_prefix.is_empty() {
            if req.args.len() < self.args_prefix.len() {
                return false;
            }
            if req.args[..self.args_prefix.len()] != self.args_prefix[..] {
                return false;
            }
        }
        if self.path_glob.is_some() {
            let Some(ref path) = req.path else {
                return false;
            };
            let Some(matcher) = compiled_glob else {
                return false;
            };
            let norm = normalize_match_path(path);
            if !matcher.is_match(&norm) {
                return false;
            }
        }
        true
    }
}

/// Errors loading or validating permission rules.
#[derive(Debug, Error)]
pub enum PermissionError {
    /// Invalid TOML or rule syntax.
    #[error(
        "Invalid permission rule configuration.\n\
         Why: {reason}\n\
         Try: fix the rule syntax in your `kodai.toml` or `.kodai/approvals.toml`."
    )]
    InvalidRules {
        /// Detail.
        reason: String,
    },

    /// Contradictory rules at identical specificity.
    #[error(
        "Contradictory permission rules detected.\n\
         Why: {reason}\n\
         Try: remove or narrow one of the conflicting rules."
    )]
    Contradiction {
        /// Detail.
        reason: String,
    },

    /// Persisted project approval file failed integrity/no-widening check.
    #[error(
        "Project approval store verification failed.\n\
         Why: {reason}\n\
         Try: delete `.kodai/approvals.toml` and re-approve interactively."
    )]
    TamperedStore {
        /// Detail.
        reason: String,
    },
}

/// Validated rule set plus any shadowed-rule warnings.
#[derive(Debug, Clone, Default)]
pub struct RuleSet {
    /// Validated rules.
    pub rules: Vec<PermissionRule>,
    /// Warnings about rules shadowed by earlier/identical-specificity rules.
    pub warnings: Vec<String>,
    /// Precompiled case-insensitive glob matchers aligned with `rules`.
    compiled_globs: Vec<Option<GlobMatcher>>,
}

impl RuleSet {
    /// Validate a list of [`PermissionRule`]s, rejecting contradictions,
    /// precompiling path globs, and flagging shadowed rules.
    pub fn from_rules(rules: Vec<PermissionRule>) -> Result<Self, PermissionError> {
        let mut warnings = Vec::new();
        let mut compiled_globs = Vec::with_capacity(rules.len());
        for (i, r) in rules.iter().enumerate() {
            if r.tool.trim().is_empty() {
                return Err(PermissionError::InvalidRules {
                    reason: format!("rule #{i} has empty `tool`"),
                });
            }
            if r.argv0.is_some() && !r.any_of_argv0.is_empty() {
                return Err(PermissionError::InvalidRules {
                    reason: format!("rule #{i} cannot set both `argv0` and `any_of_argv0`"),
                });
            }
            let matcher = if let Some(ref pat) = r.path_glob {
                let norm_pat = normalize_glob_pattern(pat);
                let glob = GlobBuilder::new(&norm_pat)
                    .case_insensitive(true)
                    .build()
                    .map_err(|e| PermissionError::InvalidRules {
                        reason: format!("rule #{i} has invalid `path_glob` '{pat}': {e}"),
                    })?;
                Some(glob.compile_matcher())
            } else {
                None
            };
            compiled_globs.push(matcher);
            for (j, other) in rules.iter().enumerate().skip(i + 1) {
                if same_selector(r, other) {
                    if r.decision != other.decision {
                        return Err(PermissionError::Contradiction {
                            reason: format!(
                                "rules #{i} and #{j} for tool '{}' have identical selectors \
                                 but conflicting decisions ({:?} vs {:?})",
                                r.tool, r.decision, other.decision
                            ),
                        });
                    }
                    warnings.push(format!(
                        "rule #{j} for tool '{}' is shadowed by identical rule #{i}",
                        other.tool
                    ));
                }
            }
        }
        Ok(Self {
            rules,
            warnings,
            compiled_globs,
        })
    }
}

fn same_selector(a: &PermissionRule, b: &PermissionRule) -> bool {
    a.tool == b.tool
        && a.argv0.as_deref().map(normalize_argv0) == b.argv0.as_deref().map(normalize_argv0)
        && a.any_of_argv0
            .iter()
            .map(|s| normalize_argv0(s))
            .collect::<Vec<_>>()
            == b.any_of_argv0
                .iter()
                .map(|s| normalize_argv0(s))
                .collect::<Vec<_>>()
        && a.args_prefix == b.args_prefix
        && a.path_glob.as_deref().map(normalize_glob_pattern)
            == b.path_glob.as_deref().map(normalize_glob_pattern)
}

fn normalize_argv0(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let lower = base.to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".com", ".ps1"] {
        if let Some(stripped) = lower.strip_suffix(ext) {
            return stripped.to_string();
        }
    }
    lower
}

fn normalize_glob_pattern(pat: &str) -> String {
    let mut s = pat.replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    while let Some(rest) = s.strip_prefix('/') {
        s = rest.to_string();
    }
    s
}

fn normalize_match_path(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|p| *p != "..") {
                    parts.pop();
                } else {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

/// Request evaluated by [`decide`].
#[derive(Debug, Clone)]
pub struct ActionRequest {
    /// Tool name (`"read_file"`, `"edit"`, `"write_file"`, `"shell"`, etc.).
    pub tool: String,
    /// For command execution: `argv[0]`.
    pub argv0: Option<String>,
    /// For command execution: `argv[1..]`.
    pub args: Vec<String>,
    /// Target workspace-relative path, if any.
    pub path: Option<String>,
    /// Whether the action mutates state or runs external commands.
    pub is_mutating: bool,
    /// Sensitive class for taint enforcement.
    pub sensitive: SensitiveClass,
}

/// Evaluation context for [`decide`].
#[derive(Debug, Clone, Default)]
pub struct PolicyCtx {
    /// Active autonomy mode.
    pub mode: AutonomyMode,
    /// Configured rules (global + project + persisted exact approvals).
    pub rules: RuleSet,
    /// Tools approved for the current session.
    pub session_allowed_tools: HashSet<String>,
    /// Current taint state.
    pub taint: TaintState,
}

/// Result of [`decide`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Execute without prompting.
    Allow,
    /// Prompt user with explanation.
    Ask(String),
    /// Block unconditionally with explanation.
    Deny(String),
}

/// Evaluate `req` against `ctx` using deny-wins and most-specific-match semantics.
#[must_use]
pub fn decide(req: &ActionRequest, ctx: &PolicyCtx) -> Decision {
    let mut best_allow: Option<(u32, &PermissionRule)> = None;
    let mut best_ask: Option<(u32, &PermissionRule)> = None;
    let mut best_deny: Option<(u32, &PermissionRule)> = None;

    for (idx, rule) in ctx.rules.rules.iter().enumerate() {
        let matcher = ctx.rules.compiled_globs.get(idx).and_then(Option::as_ref);
        if !rule.matches(req, matcher) {
            continue;
        }
        let spec = rule.specificity();
        match rule.decision {
            RuleDecision::Deny => {
                if best_deny.is_none_or(|(s, _)| spec > s) {
                    best_deny = Some((spec, rule));
                }
            }
            RuleDecision::Ask => {
                if best_ask.is_none_or(|(s, _)| spec > s) {
                    best_ask = Some((spec, rule));
                }
            }
            RuleDecision::Allow => {
                if best_allow.is_none_or(|(s, _)| spec > s) {
                    best_allow = Some((spec, rule));
                }
            }
        }
    }

    // Deny always wins over Ask and Allow.
    if let Some((_, rule)) = best_deny {
        return Decision::Deny(
            rule.reason
                .clone()
                .unwrap_or_else(|| format!("denied by policy rule for tool '{}'", rule.tool)),
        );
    }

    // Plan mode denies all mutating actions and asks for sensitive non-mutating reads/network.
    if ctx.mode == AutonomyMode::Plan {
        if req.is_mutating {
            return Decision::Deny(format!(
                "plan mode is read-only; mutating tool '{}' is denied",
                req.tool
            ));
        }
        if req.sensitive != SensitiveClass::None {
            return Decision::Ask(format!(
                "plan mode requires confirmation for sensitive action ({:?}) on tool '{}'",
                req.sensitive, req.tool
            ));
        }
    }

    // Taint tracking forces sensitive classes to Ask regardless of Allow rules.
    if ctx.taint.is_tainted() && req.sensitive != SensitiveClass::None {
        return Decision::Ask(format!(
            "context is tainted by untrusted content ({}); explicit confirmation required for {:?}",
            ctx.taint.sources().join(", "),
            req.sensitive
        ));
    }

    // Explicit Ask rule beats Allow at equal or higher specificity; if an Ask rule
    // exists and Allow is not strictly more specific, prefer Ask (fail-closed).
    if let Some((ask_spec, rule)) = best_ask {
        let allow_more_specific = best_allow.is_some_and(|(allow_spec, _)| allow_spec > ask_spec);
        if !allow_more_specific {
            return Decision::Ask(
                rule.reason
                    .clone()
                    .unwrap_or_else(|| format!("confirmation required for tool '{}'", rule.tool)),
            );
        }
    }

    if best_allow.is_some() {
        return Decision::Allow;
    }

    if !req.is_mutating && req.sensitive == SensitiveClass::None {
        return Decision::Allow;
    }

    // Sensitive actions still require confirmation even if the tool name was session-allowed.
    if ctx.session_allowed_tools.contains(&req.tool)
        && ctx.mode != AutonomyMode::Plan
        && req.sensitive == SensitiveClass::None
    {
        return Decision::Allow;
    }

    match ctx.mode {
        AutonomyMode::Plan => Decision::Allow, // non-mutating non-sensitive handled above
        AutonomyMode::Ask => {
            Decision::Ask(format!("tool '{}' requires approval in Ask mode", req.tool))
        }
        AutonomyMode::Auto => {
            if req.sensitive == SensitiveClass::None {
                Decision::Allow
            } else {
                Decision::Ask(format!(
                    "sensitive action ({:?}) for tool '{}' requires confirmation",
                    req.sensitive, req.tool
                ))
            }
        }
    }
}

/// Persisted project-scoped approval entry storing the exact rule text and SHA-256.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistedApproval {
    /// Exact TOML-serialized rule text.
    pub exact_rule_toml: String,
    /// Hex-encoded SHA-256 of `exact_rule_toml`.
    pub rule_sha256: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalsFile {
    version: u32,
    approvals: Vec<PersistedApproval>,
}

fn validate_persisted_rule(rule: &PermissionRule) -> Result<(), String> {
    if rule.tool.trim().is_empty() || rule.tool == "*" || rule.decision != RuleDecision::Allow {
        return Err("only exact, non-wildcard Allow rules may be persisted".to_string());
    }
    let tool_lower = rule.tool.to_ascii_lowercase();
    if matches!(
        tool_lower.as_str(),
        "shell" | "exec" | "bash" | "sh" | "zsh" | "cmd" | "powershell" | "pwsh"
    ) {
        let has_argv = rule.argv0.as_deref().is_some_and(|a| !a.trim().is_empty())
            || (!rule.any_of_argv0.is_empty()
                && rule.any_of_argv0.iter().all(|a| !a.trim().is_empty()));
        if !has_argv || rule.args_prefix.is_empty() {
            return Err(
                "shell approvals must specify `argv0`/`any_of_argv0` and a non-empty `args_prefix`"
                    .to_string(),
            );
        }
    }
    if matches!(
        tool_lower.as_str(),
        "write_file"
            | "edit"
            | "read_file"
            | "delete_file"
            | "delete"
            | "patch"
            | "search"
            | "grep"
    ) {
        let Some(ref glob) = rule.path_glob else {
            return Err(format!(
                "file tool '{}' approval must specify a narrow `path_glob`",
                rule.tool
            ));
        };
        let norm = normalize_glob_pattern(glob.trim());
        if norm.is_empty() || matches!(norm.as_str(), "*" | "**" | "**/*") {
            return Err(format!(
                "file tool '{}' approval cannot use overly broad `path_glob` '{glob}'",
                rule.tool
            ));
        }
    }
    Ok(())
}

/// Load and verify persisted project approvals (refuses symlinks, oversized files,
/// widening rules, and tampered hashes).
pub fn load_project_approvals(path: &Path) -> Result<Vec<PermissionRule>, PermissionError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(PermissionError::TamperedStore {
                reason: format!("cannot stat '{}': {e}", path.display()),
            });
        }
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(PermissionError::TamperedStore {
            reason: format!("approvals store '{}' is not a regular file", path.display()),
        });
    }
    let f = File::open(path).map_err(|e| PermissionError::TamperedStore {
        reason: format!("cannot read '{}': {e}", path.display()),
    })?;
    let mut raw = String::new();
    f.take(MAX_APPROVALS_FILE_BYTES.saturating_add(1))
        .read_to_string(&mut raw)
        .map_err(|e| PermissionError::TamperedStore {
            reason: format!("cannot read '{}': {e}", path.display()),
        })?;
    if raw.len() as u64 > MAX_APPROVALS_FILE_BYTES {
        return Err(PermissionError::TamperedStore {
            reason: format!(
                "approvals store '{}' exceeds size cap ({MAX_APPROVALS_FILE_BYTES} bytes)",
                path.display()
            ),
        });
    }
    let file: ApprovalsFile = toml::from_str(&raw).map_err(|e| PermissionError::TamperedStore {
        reason: format!("invalid approvals TOML: {e}"),
    })?;
    if file.version != 1 {
        return Err(PermissionError::TamperedStore {
            reason: format!("unsupported approvals version {}", file.version),
        });
    }
    if file.approvals.len() > MAX_APPROVALS_RULES {
        return Err(PermissionError::TamperedStore {
            reason: format!("approvals store exceeds rule count cap ({MAX_APPROVALS_RULES})"),
        });
    }
    let mut out = Vec::with_capacity(file.approvals.len());
    for entry in file.approvals {
        let computed = sha256_hex(entry.exact_rule_toml.as_bytes());
        if computed != entry.rule_sha256 {
            return Err(PermissionError::TamperedStore {
                reason: "approval hash mismatch (possible tampering)".to_string(),
            });
        }
        let rule: PermissionRule =
            toml::from_str(&entry.exact_rule_toml).map_err(|e| PermissionError::TamperedStore {
                reason: format!("corrupt persisted rule: {e}"),
            })?;
        validate_persisted_rule(&rule).map_err(|reason| PermissionError::TamperedStore {
            reason: format!("persisted project approval rejected: {reason}"),
        })?;
        out.push(rule);
    }
    RuleSet::from_rules(out.clone()).map_err(|e| PermissionError::TamperedStore {
        reason: format!("persisted rule set invalid: {e}"),
    })?;
    Ok(out)
}

fn effective_parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// Save a single exact `Allow` rule to `.kodai/approvals.toml` with its SHA-256 hash.
pub fn save_project_approval(path: &Path, rule: &PermissionRule) -> Result<(), PermissionError> {
    validate_persisted_rule(rule).map_err(|reason| PermissionError::InvalidRules { reason })?;
    let mut existing_rules = load_project_approvals(path)?;
    if existing_rules.len() >= MAX_APPROVALS_RULES && !existing_rules.contains(rule) {
        return Err(PermissionError::InvalidRules {
            reason: format!("project approval store reached cap ({MAX_APPROVALS_RULES})"),
        });
    }

    let exact_new = toml::to_string(rule).map_err(|e| PermissionError::InvalidRules {
        reason: format!("failed to serialize rule: {e}"),
    })?;
    let new_hash = sha256_hex(exact_new.as_bytes());

    let mut approvals = Vec::with_capacity(existing_rules.len().saturating_add(1));
    let mut seen_new = false;
    for existing_rule in &existing_rules {
        let exact_toml =
            toml::to_string(existing_rule).map_err(|e| PermissionError::InvalidRules {
                reason: format!("failed to re-serialize verified rule: {e}"),
            })?;
        let hash = sha256_hex(exact_toml.as_bytes());
        if hash == new_hash {
            seen_new = true;
        }
        approvals.push(PersistedApproval {
            exact_rule_toml: exact_toml,
            rule_sha256: hash,
        });
    }
    if !seen_new {
        existing_rules.push(rule.clone());
        RuleSet::from_rules(existing_rules)?;
        approvals.push(PersistedApproval {
            exact_rule_toml: exact_new,
            rule_sha256: new_hash,
        });
    } else {
        RuleSet::from_rules(existing_rules)?;
    }

    let existing = ApprovalsFile {
        version: 1,
        approvals,
    };

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| PermissionError::InvalidRules {
                reason: format!("failed to create '{}': {e}", parent.display()),
            })?;
        }
    }
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(PermissionError::TamperedStore {
                reason: format!("refusing to overwrite symlink '{}'", path.display()),
            });
        }
    }

    let serialized =
        toml::to_string_pretty(&existing).map_err(|e| PermissionError::InvalidRules {
            reason: format!("failed to serialize approvals file: {e}"),
        })?;
    let parent = effective_parent_dir(path);
    let mut tmp =
        tempfile::NamedTempFile::new_in(parent).map_err(|e| PermissionError::InvalidRules {
            reason: format!("failed to create temp file in '{}': {e}", parent.display()),
        })?;
    tmp.write_all(serialized.as_bytes())
        .map_err(|e| PermissionError::InvalidRules {
            reason: format!("failed to write temp approvals file: {e}"),
        })?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| PermissionError::InvalidRules {
            reason: format!("failed to fsync temp approvals file: {e}"),
        })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o600));
    }
    tmp.persist(path)
        .map_err(|e| PermissionError::InvalidRules {
            reason: format!("failed to commit '{}': {}", path.display(), e.error),
        })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(64);
    for b in digest {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn shell_req(argv0: &str, args: &[&str], sensitive: SensitiveClass) -> ActionRequest {
        ActionRequest {
            tool: "shell".to_string(),
            argv0: Some(argv0.to_string()),
            args: args.iter().map(|s| (*s).to_string()).collect(),
            path: None,
            is_mutating: true,
            sensitive,
        }
    }

    #[test]
    fn deny_always_wins_over_more_specific_allow() {
        let rules = RuleSet::from_rules(vec![
            PermissionRule {
                tool: "shell".to_string(),
                argv0: Some("sudo".to_string()),
                any_of_argv0: vec![],
                args_prefix: vec!["ls".to_string()],
                path_glob: None,
                decision: RuleDecision::Allow,
                reason: None,
            },
            PermissionRule {
                tool: "shell".to_string(),
                argv0: None,
                any_of_argv0: vec!["sudo".to_string(), "su".to_string()],
                args_prefix: vec![],
                path_glob: None,
                decision: RuleDecision::Deny,
                reason: Some("privilege escalation blocked".to_string()),
            },
        ])
        .expect("valid rules");

        let ctx = PolicyCtx {
            mode: AutonomyMode::Auto,
            rules,
            ..Default::default()
        };
        let dec = decide(
            &shell_req("sudo", &["ls"], SensitiveClass::ShellSideEffect),
            &ctx,
        );
        assert!(matches!(dec, Decision::Deny(_)));
    }

    #[test]
    fn plan_mode_asks_for_non_mutating_sensitive_even_with_allow_rule() {
        let rules = RuleSet::from_rules(vec![PermissionRule {
            tool: "web_fetch".to_string(),
            argv0: None,
            any_of_argv0: vec![],
            args_prefix: vec![],
            path_glob: None,
            decision: RuleDecision::Allow,
            reason: None,
        }])
        .expect("rules");
        let ctx = PolicyCtx {
            mode: AutonomyMode::Plan,
            rules,
            ..Default::default()
        };
        let req = ActionRequest {
            tool: "web_fetch".to_string(),
            argv0: None,
            args: vec![],
            path: None,
            is_mutating: false,
            sensitive: SensitiveClass::Network,
        };
        assert!(matches!(decide(&req, &ctx), Decision::Ask(_)));
    }

    #[test]
    fn specificity_tie_lets_any_of_argv0_ask_beat_argv0_allow_and_normalizes_argv0_and_paths() {
        let rules = RuleSet::from_rules(vec![
            PermissionRule {
                tool: "shell".to_string(),
                argv0: Some("cargo".to_string()),
                any_of_argv0: vec![],
                args_prefix: vec![],
                path_glob: None,
                decision: RuleDecision::Allow,
                reason: None,
            },
            PermissionRule {
                tool: "shell".to_string(),
                argv0: None,
                any_of_argv0: vec!["cargo".to_string(), "npm".to_string()],
                args_prefix: vec![],
                path_glob: None,
                decision: RuleDecision::Ask,
                reason: Some("confirm package manager".to_string()),
            },
            PermissionRule {
                tool: "edit".to_string(),
                argv0: None,
                any_of_argv0: vec![],
                args_prefix: vec![],
                path_glob: Some("src/**".to_string()),
                decision: RuleDecision::Allow,
                reason: None,
            },
        ])
        .expect("rules");

        let ctx = PolicyCtx {
            mode: AutonomyMode::Auto,
            rules,
            ..Default::default()
        };
        // Normalized `/usr/bin/Cargo.EXE` matches both; equal specificity -> Ask wins.
        let dec = decide(
            &shell_req(
                "/usr/bin/Cargo.EXE",
                &["test"],
                SensitiveClass::ShellSideEffect,
            ),
            &ctx,
        );
        assert!(matches!(dec, Decision::Ask(_)));

        // `./src/a/../lib.rs` normalizes to `src/lib.rs` -> matches `src/**`.
        let edit_ok = ActionRequest {
            tool: "edit".to_string(),
            argv0: None,
            args: vec![],
            path: Some("./src/a/../lib.rs".to_string()),
            is_mutating: true,
            sensitive: SensitiveClass::None,
        };
        assert_eq!(decide(&edit_ok, &ctx), Decision::Allow);

        // `../src/lib.rs` must NOT match `src/**`.
        let edit_escape = ActionRequest {
            path: Some("../src/lib.rs".to_string()),
            ..edit_ok
        };
        // In Auto mode without sensitive class it falls through to Auto Allow unless we test Ask mode.
        let ask_ctx = PolicyCtx {
            mode: AutonomyMode::Ask,
            ..ctx
        };
        assert!(matches!(decide(&edit_escape, &ask_ctx), Decision::Ask(_)));
    }

    #[test]
    fn taint_forces_ask_even_when_allow_rule_matches() {
        let rules = RuleSet::from_rules(vec![PermissionRule {
            tool: "shell".to_string(),
            argv0: Some("curl".to_string()),
            any_of_argv0: vec![],
            args_prefix: vec![],
            path_glob: None,
            decision: RuleDecision::Allow,
            reason: None,
        }])
        .expect("rules");

        let mut taint = TaintState::clean();
        taint.mark_tainted("web:https://example.com");

        let ctx = PolicyCtx {
            mode: AutonomyMode::Auto,
            rules,
            taint,
            ..Default::default()
        };
        let dec = decide(
            &shell_req("curl", &["https://evil.test"], SensitiveClass::Network),
            &ctx,
        );
        assert!(matches!(dec, Decision::Ask(_)));

        let mut ctx2 = ctx;
        ctx2.taint.clear_on_user_confirmation();
        let dec2 = decide(
            &shell_req("curl", &["https://evil.test"], SensitiveClass::Network),
            &ctx2,
        );
        assert_eq!(dec2, Decision::Allow);
    }

    #[test]
    fn rejects_contradictory_rules_widening_and_tampered_persisted_approvals() {
        let err = RuleSet::from_rules(vec![
            PermissionRule {
                tool: "edit".to_string(),
                argv0: None,
                any_of_argv0: vec![],
                args_prefix: vec![],
                path_glob: Some("src/**".to_string()),
                decision: RuleDecision::Allow,
                reason: None,
            },
            PermissionRule {
                tool: "edit".to_string(),
                argv0: None,
                any_of_argv0: vec![],
                args_prefix: vec![],
                path_glob: Some("src/**".to_string()),
                decision: RuleDecision::Deny,
                reason: None,
            },
        ]);
        assert!(matches!(err, Err(PermissionError::Contradiction { .. })));

        assert_eq!(
            effective_parent_dir(Path::new("approvals.toml")),
            Path::new(".")
        );

        let dir = TempDir::new().expect("tempdir");
        let store = dir.path().join("approvals.toml");

        // Bare shell without argv0/args_prefix and broad file globs must be rejected.
        let bare_shell = PermissionRule {
            tool: "shell".to_string(),
            argv0: None,
            any_of_argv0: vec![],
            args_prefix: vec![],
            path_glob: None,
            decision: RuleDecision::Allow,
            reason: None,
        };
        let shell_no_prefix = PermissionRule {
            argv0: Some("cargo".to_string()),
            ..bare_shell.clone()
        };
        let broad_write = PermissionRule {
            tool: "write_file".to_string(),
            argv0: None,
            any_of_argv0: vec![],
            args_prefix: vec![],
            path_glob: Some("**".to_string()),
            decision: RuleDecision::Allow,
            reason: None,
        };
        let no_glob_write = PermissionRule {
            path_glob: None,
            ..broad_write.clone()
        };
        assert!(save_project_approval(&store, &bare_shell).is_err());
        assert!(save_project_approval(&store, &shell_no_prefix).is_err());
        assert!(save_project_approval(&store, &broad_write).is_err());
        assert!(save_project_approval(&store, &no_glob_write).is_err());

        let rule = PermissionRule {
            tool: "shell".to_string(),
            argv0: Some("cargo".to_string()),
            any_of_argv0: vec![],
            args_prefix: vec!["test".to_string()],
            path_glob: None,
            decision: RuleDecision::Allow,
            reason: None,
        };
        save_project_approval(&store, &rule).expect("save");
        let loaded = load_project_approvals(&store).expect("load");
        assert_eq!(loaded, vec![rule]);

        // Tamper with the persisted file -> must fail verification.
        let raw = fs::read_to_string(&store).expect("read");
        let tampered = raw.replace("cargo", "sudo");
        fs::write(&store, tampered).expect("write");
        assert!(matches!(
            load_project_approvals(&store),
            Err(PermissionError::TamperedStore { .. })
        ));
    }
}
