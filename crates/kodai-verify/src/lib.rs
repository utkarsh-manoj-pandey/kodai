//! Tiered verification (`K17`): toolchain detection, test mapping heuristics, and `Verifier` trait.

#![forbid(unsafe_code)]

pub mod diagnostics;

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use kodai_sandbox::spawn_in_process_tree;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use diagnostics::{
    parse_diagnostics, trim_verify_output, Diagnostic, MAX_TRIMMED_VERIFY_BYTES,
};

/// Embedded default toolchain detection table (`rules/toolchains.toml`).
pub const DEFAULT_TOOLCHAINS_TOML: &str = include_str!("../../../rules/toolchains.toml");
/// Maximum raw stdout/stderr bytes captured from a verifier subprocess (256 KiB).
pub const MAX_VERIFY_RAW_BYTES: usize = 256 * 1024;
/// Default timeout per verification tier.
pub const DEFAULT_VERIFY_TIMEOUT: Duration = Duration::from_secs(120);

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
    /// Format a compact human/LLM-friendly summary of failures.
    #[must_use]
    pub fn format_for_agent(&self) -> String {
        if self.passed {
            return format!("VERIFICATION PASSED ({} tier(s)).", self.outcomes.len());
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
            let hit = spec.markers.iter().any(|m| {
                if let Some(ext_pat) = m.strip_prefix("*.") {
                    std::fs::read_dir(workspace)
                        .ok()
                        .into_iter()
                        .flatten()
                        .flatten()
                        .any(|e| {
                            e.path()
                                .extension()
                                .and_then(|s| s.to_str())
                                .is_some_and(|ex| ex.eq_ignore_ascii_case(ext_pat))
                        })
                } else {
                    workspace.join(m).exists()
                }
            });
            if hit {
                matched.push(spec.clone());
            }
        }
        matched
    }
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
        .filter(|rel| workspace.join(rel).exists())
        .collect()
}

/// Expand placeholder tokens (`{file}`, `{test_filter}`, `{test_target}`) in argv template.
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
            argv.push(part.replace("{file}", &f.to_string_lossy()));
        } else if part.contains("{test_target}") {
            let t = test_target?;
            argv.push(part.replace("{test_target}", &t.to_string_lossy()));
        } else if part.contains("{test_filter}") {
            let f = changed_file?;
            let stem = f.file_stem()?.to_str()?;
            // Avoid overly broad generic stems (`lib`, `main`, `mod`, `index`).
            if matches!(stem, "lib" | "main" | "mod" | "index" | "__init__") {
                return None;
            }
            argv.push(part.replace("{test_filter}", stem));
        } else {
            argv.push(part.clone());
        }
    }
    Some(argv)
}

/// Run verification tiers `1..=max_tier` for the first matching toolchain, stopping on first failure.
pub async fn run_tiered_verify(
    ctx: &VerifyCtx,
    table: &ToolchainsTable,
    max_tier: u8,
) -> Result<VerifyReport, VerifyError> {
    let detected = table.detect(&ctx.workspace);
    let Some(spec) = select_toolchain(&detected, &ctx.changes) else {
        return Ok(VerifyReport {
            passed: true,
            failed_tier: None,
            outcomes: Vec::new(),
        });
    };

    let primary_file = ctx.changes.files.first().map(PathBuf::as_path);
    let mapped_test =
        primary_file.and_then(|f| map_related_tests(&ctx.workspace, f).into_iter().next());

    let mut outcomes = Vec::new();
    for tier in 1..=max_tier.min(5) {
        let Some(template) = spec.command_for_tier(tier) else {
            continue;
        };
        let Some(argv) = instantiate_argv(template, primary_file, mapped_test.as_deref()) else {
            continue;
        };
        let outcome = run_argv_bounded(
            &ctx.workspace,
            tier,
            &spec.id,
            &spec.diagnostic_format,
            &argv,
            ctx.timeout,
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

    Ok(VerifyReport {
        passed: true,
        failed_tier: None,
        outcomes,
    })
}

fn select_toolchain<'a>(
    detected: &'a [ToolchainSpec],
    changes: &ChangeSet,
) -> Option<&'a ToolchainSpec> {
    for f in &changes.files {
        if let Some(ext) = f.extension().and_then(|s| s.to_str()) {
            if let Some(found) = detected.iter().find(|s| {
                s.file_extensions
                    .iter()
                    .any(|e| e.eq_ignore_ascii_case(ext))
            }) {
                return Some(found);
            }
        }
    }
    detected.first()
}

/// Run an argv command directly inside an OS process tree (never via a shell string)
/// with bounded output capture (draining excess to avoid SIGPIPE) and tree-killing timeout.
pub async fn run_argv_bounded(
    cwd: &Path,
    tier: u8,
    toolchain: &str,
    diag_format: &str,
    argv: &[String],
    timeout_dur: Duration,
) -> Result<VerifyOutcome, VerifyError> {
    let Some((prog, args)) = argv.split_first() else {
        return Err(VerifyError::Spawn {
            cmd: String::new(),
            source: std::io::Error::new(std::io::ErrorKind::InvalidInput, "empty argv"),
        });
    };
    let resolved_prog = resolve_cross_platform_prog(prog);
    let cwd = cwd.to_path_buf();
    let owned_args: Vec<String> = args.to_vec();
    let cmd_label = argv.join(" ");
    let toolchain = toolchain.to_string();
    let diag_format = diag_format.to_string();

    tokio::task::spawn_blocking(move || {
        let start = Instant::now();
        let mut cmd = Command::new(&resolved_prog);
        cmd.args(&owned_args)
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut managed = spawn_in_process_tree(&mut cmd).map_err(|source| VerifyError::Spawn {
            cmd: cmd_label.clone(),
            source,
        })?;

        let out_handle = managed.child.stdout.take().map(spawn_bounded_pipe_reader);
        let err_handle = managed.child.stderr.take().map(spawn_bounded_pipe_reader);

        let status = loop {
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

        let diagnostics = parse_diagnostics(&diag_format, &combined);
        let trimmed_output = trim_verify_output(&combined, MAX_TRIMMED_VERIFY_BYTES);
        let mut full_argv = Vec::with_capacity(1 + owned_args.len());
        full_argv.push(resolved_prog);
        full_argv.extend(owned_args);
        Ok(VerifyOutcome {
            tier,
            toolchain,
            passed: status.success(),
            exit_code: status.code(),
            duration_ms: start.elapsed().as_millis() as u64,
            command: full_argv,
            diagnostics,
            trimmed_output,
        })
    })
    .await
    .map_err(|e| VerifyError::Spawn {
        cmd: "verify worker".to_string(),
        source: std::io::Error::other(e.to_string()),
    })?
}

fn spawn_bounded_pipe_reader<R: Read + Send + 'static>(
    mut reader: R,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut chunk = [0_u8; 4096];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    // Retain up to MAX_VERIFY_RAW_BYTES, then drain and discard the rest
                    // so the child never hits a spurious SIGPIPE/BrokenPipe.
                    let remaining = MAX_VERIFY_RAW_BYTES.saturating_sub(kept.len());
                    if remaining > 0 {
                        let take = n.min(remaining);
                        kept.extend_from_slice(&chunk[..take]);
                    }
                }
            }
        }
        kept
    })
}

fn resolve_cross_platform_prog(prog: &str) -> String {
    if cfg!(windows) {
        if prog == "python3" && !command_exists("python3") {
            if command_exists("python") {
                return "python".to_string();
            }
            if command_exists("py") {
                return "py".to_string();
            }
        }
        if prog == "npx" && !command_exists("npx") && command_exists("npx.cmd") {
            return "npx.cmd".to_string();
        }
        if prog == "npm" && !command_exists("npm") && command_exists("npm.cmd") {
            return "npm.cmd".to_string();
        }
    }
    prog.to_string()
}

fn command_exists(name: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        let p = dir.join(name);
        p.is_file() || (cfg!(windows) && dir.join(format!("{name}.exe")).is_file())
    })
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

        let ts_err =
            "src/app.ts(8,14): error TS2322: Type 'string' is not assignable to type 'number'.\n";
        let d_ts = parse_diagnostics("tsc", ts_err);
        assert_eq!(d_ts[0].file.as_deref(), Some("src/app.ts"));
        assert_eq!(d_ts[0].line, Some(8));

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
