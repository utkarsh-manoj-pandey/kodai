//! Tiered verification (`K17`): toolchain detection, test mapping heuristics, and `Verifier` trait.

#![forbid(unsafe_code)]

pub mod diagnostics;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use kodai_sandbox::spawn_in_process_tree;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use diagnostics::{
    parse_diagnostics, strip_ansi_escapes, trim_verify_output, Diagnostic, MAX_TRIMMED_VERIFY_BYTES,
};

/// Embedded default toolchain detection table (`rules/toolchains.toml`).
pub const DEFAULT_TOOLCHAINS_TOML: &str = include_str!("../../../rules/toolchains.toml");
/// Maximum head bytes retained from a verifier subprocess stream (64 KiB).
const MAX_VERIFY_HEAD_BYTES: usize = 64 * 1024;
/// Maximum tail bytes retained from a verifier subprocess stream (192 KiB).
const MAX_VERIFY_TAIL_BYTES: usize = 192 * 1024;
/// Maximum total raw stdout/stderr bytes captured from a verifier subprocess (256 KiB).
pub const MAX_VERIFY_RAW_BYTES: usize = MAX_VERIFY_HEAD_BYTES + MAX_VERIFY_TAIL_BYTES;
/// Default timeout per verification tier.
pub const DEFAULT_VERIFY_TIMEOUT: Duration = Duration::from_secs(120);

/// Safe environment variable allowlist forwarded to verifier subprocesses.
const ALLOWED_ENV_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "USERPROFILE",
    "LANG",
    "LC_ALL",
    "TERM",
    "TMP",
    "TEMP",
    "TMPDIR",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "GOPATH",
    "GOMODCACHE",
    "GOCACHE",
    "SystemRoot",
    "COMSPEC",
    "PATHEXT",
    "APPDATA",
    "LOCALAPPDATA",
];

/// Errors returned while loading toolchain configs or executing verifiers.
#[derive(Debug, Error)]
pub enum VerifyError {
    /// Failed to parse `toolchains.toml`.
    #[error("Failed to parse toolchains table: {0}")]
    Parse(#[from] toml::de::Error),
    /// Subprocess failed to start.
    #[error("Failed to run verification command '{cmd}': {source}")]
    Spawn {
        /// Command summary.
        cmd: String,
        /// IO error.
        source: std::io::Error,
    },
    /// Verification timed out.
    #[error("Verification command '{cmd}' timed out after {secs}s.")]
    Timeout {
        /// Command summary.
        cmd: String,
        /// Timeout in seconds.
        secs: u64,
    },
    /// Verification was cancelled by caller.
    #[error("Verification was cancelled.")]
    Cancelled,
}

/// Set of workspace-relative files changed in a step.
#[derive(Debug, Clone, Default)]
pub struct ChangeSet {
    /// Changed relative file paths.
    pub files: Vec<PathBuf>,
}

/// Verification tier levels per K17.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[repr(u8)]
pub enum VerifyTier {
    /// Tier 1: fast syntax check.
    Syntax = 1,
    /// Tier 2: scoped typecheck / compile.
    Typecheck = 2,
    /// Tier 3: lint check.
    Lint = 3,
    /// Tier 4: targeted tests.
    TargetedTests = 4,
    /// Tier 5: full test suite.
    FullTests = 5,
}

/// Outcome of executing a single verification tier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyOutcome {
    /// Tier executed.
    pub tier: u8,
    /// Toolchain identifier (e.g. `rust`, `python`, `override`).
    pub toolchain: String,
    /// True when exit status was 0.
    pub passed: bool,
    /// True when the check ran but matched no tests / was effectively skipped.
    #[serde(default)]
    pub skipped: bool,
    /// Exit code if terminated normally.
    pub exit_code: Option<i32>,
    /// Elapsed wall time in milliseconds.
    pub duration_ms: u64,
    /// Command executed.
    pub command: Vec<String>,
    /// Parsed compiler/test diagnostics.
    pub diagnostics: Vec<Diagnostic>,
    /// Trimmed error-bearing excerpt.
    pub trimmed_output: String,
}

/// Structured report returned to the agent loop (never raw unbounded logs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyReport {
    /// True when every executed tier passed.
    pub passed: bool,
    /// First failing tier (if any).
    pub failed_tier: Option<u8>,
    /// Outcomes executed in ascending tier order.
    pub outcomes: Vec<VerifyOutcome>,
}

impl VerifyReport {
    /// Format a compact human/LLM-friendly summary of outcomes.
    #[must_use]
    pub fn format_for_agent(&self) -> String {
        if self.outcomes.is_empty() {
            return "VERIFICATION SKIPPED (0 tier(s) executed; no matching toolchain or checks configured)."
                .to_string();
        }
        if self.passed {
            let skipped = self.outcomes.iter().filter(|o| o.skipped).count();
            if skipped == 0 {
                return format!("VERIFICATION PASSED ({} tier(s)).", self.outcomes.len());
            }
            let mut out = format!(
                "VERIFICATION PASSED ({} tier(s), {skipped} skipped/no-tests):",
                self.outcomes.len()
            );
            for o in self.outcomes.iter().filter(|o| o.skipped) {
                out.push_str(&format!(
                    "\n- Tier {} ({}) skipped: {}",
                    o.tier,
                    o.toolchain,
                    o.command.join(" ")
                ));
                for d in o.diagnostics.iter().take(3) {
                    out.push_str(&format!("\n  [{}] {}", d.severity, d.message));
                }
            }
            return out;
        }
        let mut out = String::from("VERIFICATION FAILED:\n");
        for o in &self.outcomes {
            if o.passed {
                continue;
            }
            out.push_str(&format!(
                "- Tier {} ({}) failed (exit {:?}): {}\n",
                o.tier,
                o.toolchain,
                o.exit_code,
                o.command.join(" ")
            ));
            for d in o.diagnostics.iter().take(10) {
                match (&d.file, d.line) {
                    (Some(f), Some(l)) => {
                        out.push_str(&format!("  {f}:{l}: [{}] {}\n", d.severity, d.message))
                    }
                    _ => out.push_str(&format!("  [{}] {}\n", d.severity, d.message)),
                }
            }
            if o.diagnostics.is_empty() && !o.trimmed_output.is_empty() {
                out.push_str(&o.trimmed_output);
                out.push('\n');
            }
        }
        out.trim().to_string()
    }
}

/// Single toolchain rule loaded from `rules/toolchains.toml`.
#[derive(Debug, Clone, Deserialize)]
pub struct ToolchainSpec {
    /// Unique identifier (`rust`, `python`, `typescript`, ...).
    pub id: String,
    /// Display name.
    pub name: String,
    /// Marker files/globs in workspace root.
    pub markers: Vec<String>,
    /// Tier 1 command template.
    #[serde(default)]
    pub tier1: Option<Vec<String>>,
    /// Tier 2 command template.
    #[serde(default)]
    pub tier2: Option<Vec<String>>,
    /// Tier 3 command template.
    #[serde(default)]
    pub tier3: Option<Vec<String>>,
    /// Tier 4 command template.
    #[serde(default)]
    pub tier4: Option<Vec<String>>,
    /// Tier 5 command template.
    #[serde(default)]
    pub tier5: Option<Vec<String>>,
    /// Diagnostic parser key (`rustc`, `tsc`, `pytest`, `go`, `generic`).
    #[serde(default = "default_diag_fmt")]
    pub diagnostic_format: String,
    /// File extensions belonging to this toolchain.
    #[serde(default)]
    pub file_extensions: Vec<String>,
}

fn default_diag_fmt() -> String {
    "generic".to_string()
}

impl ToolchainSpec {
    /// Return command template for `tier` (1..=5).
    #[must_use]
    pub fn command_for_tier(&self, tier: u8) -> Option<&[String]> {
        match tier {
            1 => self.tier1.as_deref(),
            2 => self.tier2.as_deref(),
            3 => self.tier3.as_deref(),
            4 => self.tier4.as_deref(),
            5 => self.tier5.as_deref(),
            _ => None,
        }
    }
}

/// Parsed `rules/toolchains.toml` table.
#[derive(Debug, Clone, Deserialize)]
pub struct ToolchainsTable {
    /// Ordered toolchain definitions.
    pub toolchain: Vec<ToolchainSpec>,
}

impl ToolchainsTable {
    /// Load the bundled default table.
    pub fn load_default() -> Result<Self, VerifyError> {
        Ok(toml::from_str(DEFAULT_TOOLCHAINS_TOML)?)
    }

    /// Detect matching toolchains for `workspace`.
    #[must_use]
    pub fn detect(&self, workspace: &Path) -> Vec<ToolchainSpec> {
        let mut matched = Vec::new();
        for spec in &self.toolchain {
            // Require a preconfigured build directory before activating cmake/ctest.
            if spec.id == "cmake" && !workspace.join("build").is_dir() {
                continue;
            }
            let hit = spec.markers.iter().any(|m| {
                if let Some(ext_pat) = m.strip_prefix("*.") {
                    dir_contains_extension(workspace, ext_pat, 2)
                } else {
                    workspace.join(m).is_file()
                }
            });
            if hit {
                matched.push(spec.clone());
            }
        }
        matched
    }
}

fn dir_contains_extension(dir: &Path, ext_pat: &str, remaining_depth: usize) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if ft.is_file()
            && path
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|ex| ex.eq_ignore_ascii_case(ext_pat))
        {
            return true;
        }
        if ft.is_dir() && remaining_depth > 1 {
            let name = entry.file_name();
            if name != ".git"
                && name != "target"
                && name != "node_modules"
                && name != "bin"
                && dir_contains_extension(&path, ext_pat, remaining_depth - 1)
            {
                return true;
            }
        }
    }
    false
}

/// Execution context for a [`Verifier`].
#[derive(Debug, Clone)]
pub struct VerifyCtx {
    /// Workspace root.
    pub workspace: PathBuf,
    /// Changed files triggering verification.
    pub changes: ChangeSet,
    /// Per-command timeout.
    pub timeout: Duration,
    /// Optional explicit command overrides (e.g. from `kodai.toml` or `KODAI.md`).
    pub overrides: BTreeMap<String, String>,
}

/// Trait implemented by tiered verifiers (K17).
pub trait Verifier: Send + Sync {
    /// Tier number (`1..=5`).
    fn tier(&self) -> u8;
    /// Return true if this verifier applies to `changes`.
    fn applicable(&self, changes: &ChangeSet) -> bool;
    /// Run the verification check asynchronously.
    fn run(
        &self,
        ctx: &VerifyCtx,
    ) -> impl std::future::Future<Output = Result<VerifyOutcome, VerifyError>> + Send;
}

/// Map a changed source file to candidate related test paths in `workspace`.
#[must_use]
pub fn map_related_tests(workspace: &Path, changed_file: &Path) -> Vec<PathBuf> {
    let Some(stem) = changed_file.file_stem().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let ext = changed_file
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let parent = changed_file.parent().unwrap_or_else(|| Path::new(""));

    let mut candidates = Vec::new();
    match ext {
        "rs" => {
            candidates.push(parent.join(format!("{stem}_test.rs")));
            candidates.push(PathBuf::from("tests").join(format!("{stem}.rs")));
            candidates.push(PathBuf::from("tests").join(format!("{stem}_test.rs")));
        }
        "py" => {
            candidates.push(parent.join(format!("test_{stem}.py")));
            candidates.push(parent.join(format!("{stem}_test.py")));
            candidates.push(PathBuf::from("tests").join(format!("test_{stem}.py")));
            candidates.push(PathBuf::from("tests").join(format!("{stem}_test.py")));
        }
        "ts" | "tsx" | "js" | "jsx" => {
            candidates.push(parent.join(format!("{stem}.test.{ext}")));
            candidates.push(parent.join(format!("{stem}.spec.{ext}")));
            candidates.push(PathBuf::from("tests").join(format!("{stem}.test.{ext}")));
        }
        "go" if !stem.ends_with("_test") => {
            candidates.push(parent.join(format!("{stem}_test.go")));
        }
        _ => {}
    }

    candidates
        .into_iter()
        .filter(|rel| workspace.join(rel).is_file())
        .collect()
}

/// Expand placeholder tokens (`{file}`, `{test_filter}`, `{test_target}`) in argv template.
///
/// Rejects leading `-` file/target arguments and strictly validates `{test_filter}` matches `[A-Za-z0-9_]+`.
#[must_use]
pub fn instantiate_argv(
    template: &[String],
    changed_file: Option<&Path>,
    test_target: Option<&Path>,
) -> Option<Vec<String>> {
    let mut argv = Vec::with_capacity(template.len());
    for part in template {
        if part.contains("{file}") {
            let f = changed_file?;
            let f_str = f.to_string_lossy();
            if f_str.is_empty() || f_str.starts_with('-') {
                return None;
            }
            argv.push(part.replace("{file}", &f_str));
        } else if part.contains("{test_target}") {
            let t = test_target?;
            let t_str = t.to_string_lossy();
            if t_str.is_empty() || t_str.starts_with('-') {
                return None;
            }
            argv.push(part.replace("{test_target}", &t_str));
        } else if part.contains("{test_filter}") {
            let f = changed_file?;
            let stem = f.file_stem()?.to_str()?;
            // Avoid overly broad generic stems (`lib`, `main`, `mod`, `index`).
            if matches!(stem, "lib" | "main" | "mod" | "index" | "__init__") {
                return None;
            }
            if stem.is_empty()
                || stem.starts_with('-')
                || !stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return None;
            }
            argv.push(part.replace("{test_filter}", stem));
        } else {
            argv.push(part.clone());
        }
    }
    Some(argv)
}

/// Run verification tiers `1..=max_tier` across all changed files grouped by detected toolchain,
/// stopping on first failure.
pub async fn run_tiered_verify(
    ctx: &VerifyCtx,
    table: &ToolchainsTable,
    max_tier: u8,
) -> Result<VerifyReport, VerifyError> {
    let cancel = AtomicBool::new(false);
    run_tiered_verify_cancellable(ctx, table, max_tier, &cancel).await
}

/// Cancellable variant of [`run_tiered_verify`].
pub async fn run_tiered_verify_cancellable(
    ctx: &VerifyCtx,
    table: &ToolchainsTable,
    max_tier: u8,
    cancel: &AtomicBool,
) -> Result<VerifyReport, VerifyError> {
    let detected = table.detect(&ctx.workspace);
    if detected.is_empty() {
        return Ok(VerifyReport {
            passed: true,
            failed_tier: None,
            outcomes: Vec::new(),
        });
    }

    let groups = group_files_by_toolchain(&detected, &ctx.changes);
    let mut outcomes = Vec::new();
    let max_t = max_tier.min(5);

    for (spec_idx, files) in groups {
        let spec = &detected[spec_idx];
        for tier in 1..=max_t {
            if cancel.load(Ordering::Acquire) {
                return Err(VerifyError::Cancelled);
            }
            let override_template = find_override_template(&ctx.overrides, &spec.id, tier)?;
            let (template_owned, is_override) = match override_template {
                Some(t) => (Some(t), true),
                None => (spec.command_for_tier(tier).map(<[String]>::to_vec), false),
            };
            let Some(template) = template_owned else {
                continue;
            };
            let toolchain_label = if is_override { "override" } else { &spec.id };

            let mut seen_argv: BTreeSet<Vec<String>> = BTreeSet::new();
            let candidates: Vec<Option<&Path>> = if files.is_empty() {
                vec![None]
            } else {
                files.iter().map(|p| Some(*p)).collect()
            };

            for file_opt in candidates {
                let mapped_test =
                    file_opt.and_then(|f| map_related_tests(&ctx.workspace, f).into_iter().next());
                let Some(argv) = instantiate_argv(&template, file_opt, mapped_test.as_deref())
                else {
                    continue;
                };
                if !seen_argv.insert(argv.clone()) {
                    continue;
                }
                let outcome = run_argv_bounded_cancellable(
                    &ctx.workspace,
                    tier,
                    toolchain_label,
                    &spec.diagnostic_format,
                    &argv,
                    ctx.timeout,
                    cancel,
                )
                .await?;
                let passed = outcome.passed;
                outcomes.push(outcome);
                if !passed {
                    return Ok(VerifyReport {
                        passed: false,
                        failed_tier: Some(tier),
                        outcomes,
                    });
                }
            }
        }
    }

    Ok(VerifyReport {
        passed: true,
        failed_tier: None,
        outcomes,
    })
}

fn group_files_by_toolchain<'a>(
    detected: &[ToolchainSpec],
    changes: &'a ChangeSet,
) -> Vec<(usize, Vec<&'a Path>)> {
    if changes.files.is_empty() {
        return vec![(0, Vec::new())];
    }
    let mut grouped: BTreeMap<usize, Vec<&'a Path>> = BTreeMap::new();
    for f in &changes.files {
        if let Some(ext) = f.extension().and_then(|s| s.to_str()) {
            if let Some(idx) = detected.iter().position(|s| {
                s.file_extensions
                    .iter()
                    .any(|e| e.eq_ignore_ascii_case(ext))
            }) {
                grouped.entry(idx).or_default().push(f.as_path());
            }
        }
    }
    if grouped.is_empty() {
        vec![(0, Vec::new())]
    } else {
        grouped.into_iter().collect()
    }
}

fn find_override_template(
    overrides: &BTreeMap<String, String>,
    spec_id: &str,
    tier: u8,
) -> Result<Option<Vec<String>>, VerifyError> {
    let key_specific = format!("{spec_id}:tier{tier}");
    let key_tier = format!("tier{tier}");
    let raw = overrides
        .get(&key_specific)
        .or_else(|| overrides.get(&key_tier))
        .or_else(|| (tier == 5).then(|| overrides.get(spec_id)).flatten());
    let Some(cmd_str) = raw else {
        return Ok(None);
    };
    let argv = split_argv_safely(cmd_str).map_err(|msg| VerifyError::Spawn {
        cmd: cmd_str.clone(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidInput, msg),
    })?;
    Ok(Some(argv))
}

fn split_argv_safely(input: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else if ch == '\\' && q == '"' {
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    } else {
                        return Err("trailing backslash in override command".to_string());
                    }
                } else {
                    cur.push(ch);
                }
            }
            None => match ch {
                '\'' | '"' => quote = Some(ch),
                c if c.is_whitespace() => {
                    if !cur.is_empty() {
                        args.push(std::mem::take(&mut cur));
                    }
                }
                '\\' => {
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    } else {
                        return Err("trailing backslash in override command".to_string());
                    }
                }
                other => cur.push(other),
            },
        }
    }
    if quote.is_some() {
        return Err("unclosed quote in override command".to_string());
    }
    if !cur.is_empty() {
        args.push(cur);
    }
    if args.is_empty() {
        return Err("override command is empty".to_string());
    }
    Ok(args)
}

/// Run an argv command directly inside an OS process tree (never via a shell string)
/// with bounded head+tail output capture and tree-killing timeout.
pub async fn run_argv_bounded(
    cwd: &Path,
    tier: u8,
    toolchain: &str,
    diag_format: &str,
    argv: &[String],
    timeout_dur: Duration,
) -> Result<VerifyOutcome, VerifyError> {
    let cancel = AtomicBool::new(false);
    run_argv_bounded_cancellable(
        cwd,
        tier,
        toolchain,
        diag_format,
        argv,
        timeout_dur,
        &cancel,
    )
    .await
}

async fn run_argv_bounded_cancellable(
    cwd: &Path,
    tier: u8,
    toolchain: &str,
    diag_format: &str,
    argv: &[String],
    timeout_dur: Duration,
    cancel: &AtomicBool,
) -> Result<VerifyOutcome, VerifyError> {
    let Some((prog, args)) = argv.split_first() else {
        return Err(VerifyError::Spawn {
            cmd: String::new(),
            source: std::io::Error::new(std::io::ErrorKind::InvalidInput, "empty argv"),
        });
    };
    let resolved_prog = resolve_cross_platform_prog(prog, cwd);
    let cwd = cwd.to_path_buf();
    let owned_args: Vec<String> = args.to_vec();
    let cmd_label = argv.join(" ");
    let toolchain = toolchain.to_string();
    let diag_format = diag_format.to_string();
    let cancel_ptr = cancel.load(Ordering::Acquire);
    if cancel_ptr {
        return Err(VerifyError::Cancelled);
    }
    let cancel_flag = std::sync::Arc::new(AtomicBool::new(false));
    let cancel_worker = std::sync::Arc::clone(&cancel_flag);
    // Propagate external cancel via a lightweight poll on caller future? Better: spawn_blocking
    // checks `cancel_worker`; synchronize once per iteration via select? Actually since
    // `run_tiered_verify_cancellable` receives `&AtomicBool` (non-'static), we spawn a tiny
    // wait loop that copies caller `cancel` into `cancel_worker` while joining `handle`!
    let mut handle = tokio::task::spawn_blocking(move || {
        let start = Instant::now();
        let mut cmd = Command::new(&resolved_prog);
        cmd.args(&owned_args)
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        scrub_child_env(&mut cmd);

        let mut managed = spawn_in_process_tree(&mut cmd).map_err(|source| VerifyError::Spawn {
            cmd: cmd_label.clone(),
            source,
        })?;

        let out_handle = managed.child.stdout.take().map(spawn_bounded_pipe_reader);
        let err_handle = managed.child.stderr.take().map(spawn_bounded_pipe_reader);

        let status = loop {
            if cancel_worker.load(Ordering::Acquire) {
                let _ = managed.terminate_tree(Duration::from_millis(500));
                return Err(VerifyError::Cancelled);
            }
            match managed.child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => {
                    if start.elapsed() >= timeout_dur {
                        let _ = managed.terminate_tree(Duration::from_millis(500));
                        return Err(VerifyError::Timeout {
                            cmd: cmd_label,
                            secs: timeout_dur.as_secs(),
                        });
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(source) => {
                    let _ = managed.force_kill_tree();
                    return Err(VerifyError::Spawn {
                        cmd: cmd_label,
                        source,
                    });
                }
            }
        };

        let stdout_buf = out_handle.and_then(|h| h.join().ok()).unwrap_or_default();
        let stderr_buf = err_handle.and_then(|h| h.join().ok()).unwrap_or_default();

        let mut combined = String::from_utf8_lossy(&stdout_buf).into_owned();
        if !stderr_buf.is_empty() {
            if !combined.is_empty() {
                combined.push('\n');
            }
            combined.push_str(&String::from_utf8_lossy(&stderr_buf));
        }

        let mut diagnostics = parse_diagnostics(&diag_format, &combined);
        let mut skipped = false;
        if toolchain == "go"
            && tier == 4
            && status.success()
            && combined.contains("[no tests to run]")
        {
            skipped = true;
            diagnostics.push(Diagnostic {
                file: None,
                line: None,
                severity: "warning".to_string(),
                message: "go test reported [no tests to run] for targeted filter".to_string(),
            });
        }
        let trimmed_output = trim_verify_output(&combined, MAX_TRIMMED_VERIFY_BYTES);
        let mut full_argv = Vec::with_capacity(1 + owned_args.len());
        full_argv.push(resolved_prog);
        full_argv.extend(owned_args);
        Ok(VerifyOutcome {
            tier,
            toolchain,
            passed: status.success(),
            skipped,
            exit_code: status.code(),
            duration_ms: start.elapsed().as_millis() as u64,
            command: full_argv,
            diagnostics,
            trimmed_output,
        })
    });

    loop {
        if cancel.load(Ordering::Acquire) {
            cancel_flag.store(true, Ordering::Release);
        }
        tokio::select! {
            res = &mut handle => {
                return res.map_err(|e| VerifyError::Spawn {
                    cmd: "verify worker".to_string(),
                    source: std::io::Error::other(e.to_string()),
                })?;
            }
            () = tokio::time::sleep(Duration::from_millis(25)) => {}
        }
    }
}

fn scrub_child_env(cmd: &mut Command) {
    cmd.env_clear();
    for key in ALLOWED_ENV_VARS {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
}

fn spawn_bounded_pipe_reader<R: Read + Send + 'static>(
    mut reader: R,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut head = Vec::new();
        let mut tail: VecDeque<u8> = VecDeque::new();
        let mut omitted: u64 = 0;
        let mut chunk = [0_u8; 4096];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut slice = &chunk[..n];
                    let head_rem = MAX_VERIFY_HEAD_BYTES.saturating_sub(head.len());
                    if head_rem > 0 {
                        let take = slice.len().min(head_rem);
                        head.extend_from_slice(&slice[..take]);
                        slice = &slice[take..];
                    }
                    if !slice.is_empty() {
                        let overflow =
                            (tail.len() + slice.len()).saturating_sub(MAX_VERIFY_TAIL_BYTES);
                        if overflow > 0 {
                            let drop_from_tail = overflow.min(tail.len());
                            for _ in 0..drop_from_tail {
                                let _ = tail.pop_front();
                            }
                            omitted = omitted.saturating_add(overflow as u64);
                            if overflow > drop_from_tail {
                                slice = &slice[(overflow - drop_from_tail)..];
                            }
                        }
                        tail.extend(slice.iter().copied());
                    }
                }
            }
        }
        let mut out = Vec::with_capacity(head.len() + tail.len() + 64);
        out.extend_from_slice(&head);
        if omitted > 0 {
            let marker = format!("\n... [{omitted} bytes omitted] ...\n");
            out.extend_from_slice(marker.as_bytes());
        }
        let (t1, t2) = tail.as_slices();
        out.extend_from_slice(t1);
        out.extend_from_slice(t2);
        out
    })
}

fn resolve_cross_platform_prog(prog: &str, cwd: &Path) -> String {
    // Prefer workspace-local virtual environment binaries for Python tools.
    if matches!(prog, "python3" | "python" | "ruff" | "pytest") {
        let bin_name = if prog == "python3" { "python" } else { prog };
        let venv_candidates = if cfg!(windows) {
            [
                cwd.join(".venv")
                    .join("Scripts")
                    .join(format!("{bin_name}.exe")),
                cwd.join("venv")
                    .join("Scripts")
                    .join(format!("{bin_name}.exe")),
            ]
        } else {
            [
                cwd.join(".venv").join("bin").join(bin_name),
                cwd.join("venv").join("bin").join(bin_name),
            ]
        };
        for cand in venv_candidates {
            if cand.is_file() {
                return cand.to_string_lossy().into_owned();
            }
        }
    }

    if cfg!(windows) {
        if prog == "./gradlew" {
            let bat = cwd.join("gradlew.bat");
            if bat.is_file() {
                return bat.to_string_lossy().into_owned();
            }
            return "gradlew.bat".to_string();
        }
        if prog == "python3" && resolve_on_path("python3").is_none() {
            if let Some(p) = resolve_on_path("python") {
                return p;
            }
            if let Some(p) = resolve_on_path("py") {
                return p;
            }
        }
        if let Some(p) = resolve_on_path(prog) {
            return p;
        }
    }
    prog.to_string()
}

fn resolve_on_path(name: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        let pathext =
            std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
        pathext
            .split(';')
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect()
    } else {
        Vec::new()
    };

    for dir in std::env::split_paths(&path_var) {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p.to_string_lossy().into_owned());
        }
        for ext in &exts {
            let with_ext = dir.join(format!("{name}{ext}"));
            if with_ext.is_file() {
                return Some(with_ext.to_string_lossy().into_owned());
            }
            let lower_ext = dir.join(format!("{name}{}", ext.to_ascii_lowercase()));
            if lower_ext.is_file() {
                return Some(lower_ext.to_string_lossy().into_owned());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn detects_toolchains_for_all_ecosystems() {
        let table = ToolchainsTable::load_default().expect("load table");
        let tmp = TempDir::new().expect("tempdir");

        fs::write(tmp.path().join("Cargo.toml"), "[package]\nname=\"x\"\n").expect("cargo");
        assert!(table.detect(tmp.path()).iter().any(|t| t.id == "rust"));

        let py = TempDir::new().expect("py");
        fs::write(py.path().join("pyproject.toml"), "[project]\nname=\"x\"\n").expect("py");
        assert!(table.detect(py.path()).iter().any(|t| t.id == "python"));

        let ts = TempDir::new().expect("ts");
        fs::write(ts.path().join("tsconfig.json"), "{}").expect("ts");
        assert!(table.detect(ts.path()).iter().any(|t| t.id == "typescript"));

        let go = TempDir::new().expect("go");
        fs::write(go.path().join("go.mod"), "module example.com/x\n").expect("go");
        assert!(table.detect(go.path()).iter().any(|t| t.id == "go"));
    }

    #[test]
    fn parses_rustc_tsc_pytest_go_diagnostics_and_trims() {
        let rust_err = "src/main.rs:12:5: error[E0308]: mismatched types\n";
        let d_rs = parse_diagnostics("rustc", rust_err);
        assert_eq!(d_rs[0].file.as_deref(), Some("src/main.rs"));
        assert_eq!(d_rs[0].line, Some(12));

        let rust_multi = "\x1b[31merror[E0308]\x1b[0m: mismatched types\n --> src/lib.rs:42:9\n";
        let d_rs_m = parse_diagnostics("rustc", rust_multi);
        assert_eq!(d_rs_m[0].file.as_deref(), Some("src/lib.rs"));
        assert_eq!(d_rs_m[0].line, Some(42));

        let ts_err =
            "src/app.ts(8,14): error TS2322: Type 'string' is not assignable to type 'number'.\n";
        let d_ts = parse_diagnostics("tsc", ts_err);
        assert_eq!(d_ts[0].file.as_deref(), Some("src/app.ts"));
        assert_eq!(d_ts[0].line, Some(8));

        let ts_pretty =
            "src/app.ts:9:4 - error TS2322: Type 'number' is not assignable to type 'string'.\n";
        let d_tsp = parse_diagnostics("tsc", ts_pretty);
        assert_eq!(d_tsp[0].file.as_deref(), Some("src/app.ts"));
        assert_eq!(d_tsp[0].line, Some(9));

        let py_err = "FAILED tests/test_math.py::test_add\ntests/test_math.py:14: AssertionError\n";
        let d_py = parse_diagnostics("pytest", py_err);
        assert!(!d_py.is_empty());

        let go_err = "./worker.go:27:3: undefined: ctx\n";
        let d_go = parse_diagnostics("go", go_err);
        assert_eq!(d_go[0].file.as_deref(), Some("./worker.go"));
        assert_eq!(d_go[0].line, Some(27));

        let noisy = format!(
            "{}error: real failure here\n{}",
            "info: compiling line\n".repeat(300),
            "info: cleanup line\n".repeat(300)
        );
        let trimmed = trim_verify_output(&noisy, 600);
        assert!(trimmed.contains("real failure here"));
        assert!(trimmed.contains("lines omitted"));
        assert!(trimmed.len() <= 600);

        let long_err = format!("error: {}", "x".repeat(1000));
        let trimmed_long = trim_verify_output(&long_err, 120);
        assert!(trimmed_long.contains("error:"));
        assert!(trimmed_long.len() <= 120);
    }

    #[test]
    fn instantiate_argv_validates_placeholders() {
        let tmpl = vec!["tool".to_string(), "{file}".to_string()];
        assert!(instantiate_argv(&tmpl, Some(Path::new("-bad")), None).is_none());
        assert!(instantiate_argv(&tmpl, Some(Path::new("ok.py")), None).is_some());

        let ftmpl = vec![
            "go".to_string(),
            "test".to_string(),
            "(?i){test_filter}".to_string(),
        ];
        assert!(instantiate_argv(&ftmpl, Some(Path::new("worker.go")), None).is_some());
        assert!(instantiate_argv(&ftmpl, Some(Path::new("foo-bar.go")), None).is_none());
    }

    #[test]
    fn maps_related_tests_across_languages() {
        let tmp = TempDir::new().expect("tempdir");
        fs::create_dir_all(tmp.path().join("tests")).expect("mkdir");
        fs::write(
            tmp.path().join("tests/test_calc.py"),
            "def test_x(): pass\n",
        )
        .expect("write");
        let mapped = map_related_tests(tmp.path(), Path::new("calc.py"));
        assert_eq!(mapped, vec![PathBuf::from("tests/test_calc.py")]);
    }
}
