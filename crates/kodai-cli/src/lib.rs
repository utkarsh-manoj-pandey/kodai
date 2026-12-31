//! Kodai CLI library: command dispatch and `doctor` probe registry.

#![forbid(unsafe_code)]

pub mod doctor;
pub mod eval_cmd;
pub mod local_cmds;
pub mod mem_cmd;

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand, ValueEnum};
use kodai_core::config::AutoOrU64;
use kodai_core::{
    init_logging, AgentConfig, AgentLoop, ApprovalHandler, AutoApproveHandler, CliOverrides,
    Config, DenyAllHandler, EnvOverrides, LogConfig, LogFormat, Mode, PathEnvOverrides, PathOpts,
    Paths, SessionStore, TerminalApprovalHandler,
};
use kodai_ledger::{read_audit_records, verify_audit_dir, AuditLog};
use kodai_providers::{
    is_loopback_url, CapabilityProfile, OpenAiCompatConfig, OpenAiCompatProvider,
};
use kodai_safety::{Budget, KillSwitch};
use kodai_shadow::CheckpointManager;
use kodai_tools::ToolRegistry;

/// Formatted version string including version, git hash, and target triple.
#[must_use]
pub fn version_string() -> String {
    format!(
        "{} (git {}, target {})",
        env!("CARGO_PKG_VERSION"),
        env!("KODAI_GIT_HASH"),
        env!("KODAI_TARGET_TRIPLE")
    )
}

/// Kodai — low-RAM, model-agnostic, cross-platform autonomous coding agent.
#[derive(Debug, Parser)]
#[command(name = "kodai", version = env!("CARGO_PKG_VERSION"), about, long_about = None, disable_version_flag = true)]
pub struct Cli {
    /// Print version information (version, git hash, target triple).
    #[arg(short = 'V', long = "version")]
    pub version: bool,

    /// Log output format.
    #[arg(long = "log-format", value_enum, default_value_t = CliLogFormat::Human, global = true)]
    pub log_format: CliLogFormat,

    /// Enable portable mode (`kodai-data/` beside executable).
    #[arg(long = "portable", global = true)]
    pub portable: bool,

    /// Workspace directory (defaults to current working directory).
    #[arg(long = "workspace", global = true)]
    pub workspace: Option<PathBuf>,

    /// Subcommand to run.
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// CLI log format flag.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliLogFormat {
    /// Human-readable log lines.
    Human,
    /// Structured JSON lines.
    Json,
}

impl From<CliLogFormat> for LogFormat {
    fn from(value: CliLogFormat) -> Self {
        match value {
            CliLogFormat::Human => Self::Human,
            CliLogFormat::Json => Self::Json,
        }
    }
}

/// CLI mode flag for `kodai run`.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum RunMode {
    /// Prompt before mutating files.
    Ask,
    /// Read-only planning mode.
    Plan,
    /// Autonomous execution within policy and budget limits.
    Auto,
}

impl From<RunMode> for Mode {
    fn from(value: RunMode) -> Self {
        match value {
            RunMode::Ask => Self::Ask,
            RunMode::Plan => Self::Plan,
            RunMode::Auto => Self::Auto,
        }
    }
}

/// Top-level CLI subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run an autonomous coding task against a configured LLM provider.
    Run {
        /// Task description for Kodai.
        task: String,
        /// Provider name from `kodai.toml` (defaults to routing.default).
        #[arg(long)]
        provider: Option<String>,
        /// Override model name.
        #[arg(long)]
        model: Option<String>,
        /// Override maximum agent steps.
        #[arg(long)]
        max_steps: Option<u32>,
        /// Operating mode (`ask`, `plan`, or `auto`).
        #[arg(long, value_enum)]
        mode: Option<RunMode>,
        /// Non-interactive approval policy file (`allow_all`).
        #[arg(long)]
        yes_policy: Option<PathBuf>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Restore workspace files to a prior checkpoint.
    Undo {
        /// Specific checkpoint ID (defaults to latest).
        #[arg(long)]
        to: Option<String>,
    },
    /// List or resume saved sessions.
    Session {
        /// Session sub-action.
        #[command(subcommand)]
        action: SessionAction,
    },
    /// Diagnose environment, OS, RAM, CPU, GPU, engine, git, config, and directories.
    Doctor {
        /// Output diagnostics as JSON.
        #[arg(long)]
        json: bool,
        /// Also probe configured LLM provider endpoints (opt-in network check).
        #[arg(long)]
        providers: bool,
        /// Show detailed GPU devices, installed backends, and fix hints.
        #[arg(long)]
        gpu: bool,
    },
    /// Manage local inference engine binaries and backends (`cpu`, `vulkan`, `metal`, ...).
    Engine {
        /// Engine sub-action.
        #[command(subcommand)]
        action: EngineAction,
    },
    /// Manage local GGUF models (pull, list, remove, inspect, gc, recommend).
    Models {
        /// Models sub-action.
        #[command(subcommand)]
        action: ModelsAction,
    },
    /// Benchmark installed backends on this machine and store `backend_profile.json`.
    Tune {
        /// Model ID or GGUF path to benchmark with.
        #[arg(long)]
        model: Option<String>,
        /// Output profile as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Inspect and validate Kodai configuration.
    Config {
        /// Config action.
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Inspect or verify the hash-chained audit log.
    Audit {
        /// Audit sub-action.
        #[command(subcommand)]
        action: AuditAction,
    },
    /// Stop a running Kodai instance in the current state directory.
    Stop,
    /// Build or inspect the SQLite repository index (`.kodai/index.db`).
    Index {
        /// Output as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Render the deterministic signatures-only repo map.
    Map {
        /// Token budget for the repo map.
        #[arg(long, default_value_t = 1200)]
        budget: usize,
        /// Optional goal string for relevance ranking.
        #[arg(long, default_value = "")]
        goal: String,
    },
    /// Run an evaluation suite (e.g. `kodai eval run --suite mini --model mock`).
    Eval {
        /// Eval sub-action.
        #[command(subcommand)]
        action: EvalAction,
    },
    /// Print version information.
    #[command(hide = true)]
    Version,
}

/// Subcommands under `kodai eval`.
#[derive(Debug, Subcommand)]
pub enum EvalAction {
    /// Execute a benchmark suite and emit JSON + Markdown reports.
    Run {
        /// Suite name (`mini`).
        #[arg(long, default_value = "mini")]
        suite: String,
        /// Model/provider profile (`mock` or configured provider name).
        #[arg(long, default_value = "mock")]
        model: String,
        /// Optional output directory for `results.json` and `results.md`.
        #[arg(long)]
        out_dir: Option<PathBuf>,
        /// Max agent steps per task.
        #[arg(long, default_value_t = 12)]
        max_steps: u32,
    },
    /// Run cross-platform RSS & binary-size regression scenario (`M05` CI gate).
    Mem {
        /// Number of synthetic repo files to generate and index.
        #[arg(long, default_value_t = 20_000)]
        files: usize,
        /// Idle RSS ceiling in MiB (§12.1: 40 MB + 10% = 44).
        #[arg(long, default_value_t = 44.0)]
        idle_limit_mb: f64,
        /// Active RSS ceiling in MiB (§12.1: 120 MB + 10% = 132).
        #[arg(long, default_value_t = 132.0)]
        active_limit_mb: f64,
        /// Release binary size ceiling in MiB (§12.1: 25 MB).
        #[arg(long, default_value_t = 25.0)]
        bin_limit_mb: f64,
        /// Optional path to write JSON report.
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

/// Subcommands under `kodai engine`.
#[derive(Debug, Subcommand)]
pub enum EngineAction {
    /// List supported, installed, and active engine backends.
    List {
        /// Output as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Download, checksum-verify, and install a prebuilt engine backend.
    Install {
        /// Backend name (`cpu`, `vulkan`, `metal`).
        backend: String,
    },
    /// Remove an installed engine backend.
    Remove {
        /// Backend name.
        backend: String,
        /// Optional specific version tag.
        #[arg(long)]
        version: Option<String>,
    },
    /// Select the active engine backend.
    Use {
        /// Backend name.
        backend: String,
    },
    /// Benchmark installed backends (alias for `kodai tune`).
    Bench {
        /// Optional model ID or path.
        #[arg(long)]
        model: Option<String>,
        /// Output as JSON.
        #[arg(long)]
        json: bool,
    },
}

/// Subcommands under `kodai models`.
#[derive(Debug, Subcommand)]
pub enum ModelsAction {
    /// Pull a GGUF model from Hugging Face (`<owner>/<repo>[:quant]`) or URL.
    Pull {
        /// Hugging Face `<owner>/<repo>[:quant]` or `http(s)://...` URL.
        spec: String,
        /// Confirm download non-interactively after size preflight.
        #[arg(long)]
        yes: bool,
        /// Optional expected SHA-256 hex checksum.
        #[arg(long)]
        sha256: Option<String>,
    },
    /// List registered local models.
    List {
        /// Output as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Remove a model from the local registry (and delete its file by default).
    Rm {
        /// Model ID.
        id: String,
        /// Keep the `.gguf` file on disk and only remove the registry entry.
        #[arg(long)]
        keep_file: bool,
    },
    /// Inspect GGUF header metadata for a local model.
    Info {
        /// Model ID or `.gguf` file path.
        id_or_path: String,
        /// Output as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Garbage-collect missing or stale local models.
    Gc {
        /// Number of most-recent models to keep.
        #[arg(long, default_value_t = 3)]
        keep: usize,
        /// Remove unused models older than N days (beyond `--keep`).
        #[arg(long)]
        max_age_days: Option<u64>,
        /// Preview without deleting.
        #[arg(long)]
        dry_run: bool,
    },
    /// Recommend context size, GPU layers, and KV cache type for this machine.
    Recommend {
        /// Model ID or `.gguf` file path.
        id_or_path: String,
        /// Output as JSON.
        #[arg(long)]
        json: bool,
    },
}

/// Subcommands under `kodai audit`.
#[derive(Debug, Subcommand)]
pub enum AuditAction {
    /// Show recent audit log records.
    Show {
        /// Only show records at or after this Unix epoch timestamp (seconds).
        #[arg(long)]
        since: Option<u64>,
        /// Output as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Verify hash-chain integrity across all audit log files.
    Verify {
        /// Output verification report as JSON.
        #[arg(long)]
        json: bool,
    },
}

/// Subcommands under `kodai session`.
#[derive(Debug, Subcommand)]
pub enum SessionAction {
    /// List saved sessions.
    List {
        /// Output as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Resume a saved session with a follow-up prompt.
    Resume {
        /// Session ID to resume.
        id: String,
        /// Follow-up prompt.
        prompt: String,
        /// Non-interactive approval policy file.
        #[arg(long)]
        yes_policy: Option<PathBuf>,
    },
}

/// Subcommands under `kodai config`.
#[derive(Debug, Subcommand)]
pub enum ConfigAction {
    /// Print resolved Kodai directory paths.
    Path {
        /// Output paths as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print effective merged configuration.
    Show {
        /// Output configuration as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Validate global and project configuration files.
    Validate,
}

/// Execute the parsed CLI command and return an exit code.
pub async fn run(cli: Cli) -> Result<i32> {
    if cli.version || matches!(cli.command, Some(Command::Version)) {
        println!("kodai {}", version_string());
        return Ok(0);
    }

    let workspace = cli
        .workspace
        .clone()
        .or_else(|| std::env::current_dir().ok());

    let paths = Paths::discover(&PathOpts {
        workspace: workspace.clone(),
        portable: cli.portable,
        portable_root: None,
        env_overrides: PathEnvOverrides::from_env(),
    })?;

    let log_cfg = LogConfig {
        format: cli.log_format.into(),
        log_file: Some(paths.log_file()),
        ..LogConfig::default()
    };
    let _log_guard = match init_logging(&log_cfg) {
        Ok(g) => Some(g),
        Err(err) => {
            eprintln!("warn: logging disabled ({err})");
            None
        }
    };

    match cli.command {
        Some(Command::Run {
            task,
            provider,
            model,
            max_steps,
            mode,
            yes_policy,
            json,
        }) => {
            let ws = workspace
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("cannot determine current workspace directory"))?;
            let cfg = load_effective(&paths, Some(ws), cli.portable)?;
            run_task(
                &paths,
                ws,
                &cfg,
                &task,
                provider.as_deref(),
                model.as_deref(),
                max_steps,
                mode.map(Mode::from),
                yes_policy.as_deref(),
                json,
                None,
            )
            .await
        }
        Some(Command::Undo { to }) => {
            let ws = workspace
                .ok_or_else(|| anyhow::anyhow!("cannot determine current workspace directory"))?;
            let mgr = CheckpointManager::new(ws);
            let restored = mgr.restore(to.as_deref())?;
            println!("Restored checkpoint {} ({})", restored.id, restored.note);
            Ok(0)
        }
        Some(Command::Session { action }) => {
            run_session_action(action, &paths, cli.workspace.as_deref(), cli.portable).await
        }
        Some(Command::Doctor {
            json,
            providers,
            gpu,
        }) => {
            let ctx = doctor::ProbeCtx {
                paths,
                workspace,
                check_providers: providers,
                check_gpu: gpu,
            };
            let report = doctor::run_all(&ctx).await;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                doctor::print_human(&report);
            }
            Ok(if report.has_failures() { 1 } else { 0 })
        }
        Some(Command::Engine { action }) => local_cmds::run_engine_action(action, &paths).await,
        Some(Command::Models { action }) => local_cmds::run_models_action(action, &paths).await,
        Some(Command::Tune { model, json }) => {
            local_cmds::run_tune(&paths, model.as_deref(), json).await
        }
        Some(Command::Config { action }) => {
            run_config_action(action, &paths, workspace.as_deref(), cli.portable)
        }
        Some(Command::Audit { action }) => run_audit_action(action, &paths),
        Some(Command::Stop) => match KillSwitch::send_stop(&paths.state).await {
            Ok(()) => {
                println!("Sent stop signal to running Kodai instance.");
                Ok(0)
            }
            Err(err) => {
                eprintln!(
                        "Could not signal running Kodai instance.\nWhy: {err}\nTry: ensure a Kodai run is active in '{}'.",
                        paths.state.display()
                    );
                Ok(1)
            }
        },
        Some(Command::Index { json }) => {
            let ws = workspace
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("cannot determine current workspace directory"))?;
            eval_cmd::run_index_build(ws, json)
        }
        Some(Command::Map { budget, goal }) => {
            let ws = workspace
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("cannot determine current workspace directory"))?;
            eval_cmd::run_map(ws, budget, &goal)
        }
        Some(Command::Eval { action }) => match action {
            EvalAction::Run {
                suite,
                model,
                out_dir,
                max_steps,
            } => {
                let ws = workspace.as_deref().ok_or_else(|| {
                    anyhow::anyhow!("cannot determine current workspace directory")
                })?;
                let cfg = load_effective(&paths, Some(ws), cli.portable)?;
                eval_cmd::run_eval(ws, &cfg, &suite, &model, out_dir.as_deref(), max_steps).await
            }
            EvalAction::Mem {
                files,
                idle_limit_mb,
                active_limit_mb,
                bin_limit_mb,
                out,
            } => {
                mem_cmd::run_mem_regression(
                    files,
                    idle_limit_mb,
                    active_limit_mb,
                    bin_limit_mb,
                    out.as_deref(),
                )
                .await
            }
        },
        Some(Command::Version) => unreachable!("handled above"),
        None => {
            println!(
                "kodai {} — run `kodai --help` or `kodai doctor`.",
                version_string()
            );
            Ok(0)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_task(
    paths: &Paths,
    workspace: &Path,
    cfg: &Config,
    task: &str,
    provider_name: Option<&str>,
    model_override: Option<&str>,
    max_steps_override: Option<u32>,
    mode_override: Option<Mode>,
    yes_policy: Option<&Path>,
    json_out: bool,
    prior_messages: Option<Vec<kodai_providers::Message>>,
) -> Result<i32> {
    let approval: Box<dyn ApprovalHandler> = if let Some(policy_path) = yes_policy {
        use std::io::Read;
        let file = std::fs::File::open(policy_path)?;
        let mut content = String::new();
        file.take(1025).read_to_string(&mut content)?;
        if content.len() > 1024 {
            bail!(
                "Refusing oversized --yes-policy file '{}' (max 1024 bytes).",
                policy_path.display()
            );
        }
        if content.trim().eq_ignore_ascii_case("allow_all") {
            Box::new(AutoApproveHandler)
        } else {
            bail!(
                "Unsupported --yes-policy file '{}'. Expected 'allow_all'.",
                policy_path.display()
            );
        }
    } else if std::io::stdin().is_terminal() {
        Box::new(TerminalApprovalHandler)
    } else {
        Box::new(DenyAllHandler)
    };

    let kill_switch = KillSwitch::new();
    let _stop_guard = kill_switch.spawn_stop_listener(&paths.state).ok();
    let cancel_token = kill_switch.token();
    let ks_sig = kill_switch.clone();
    let sig_cancel = cancel_token.clone();
    let ctrlc_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = sig_cancel.cancelled() => {
                    // Wait for a possible second Ctrl+C to force-kill child trees until task aborts.
                    if tokio::signal::ctrl_c().await.is_ok() {
                        ks_sig.trigger_interrupt();
                    }
                    break;
                }
                res = tokio::signal::ctrl_c() => {
                    if res.is_ok() {
                        ks_sig.trigger_interrupt();
                    } else {
                        break;
                    }
                }
                _ = wait_terminate_signal() => {
                    ks_sig.trigger_interrupt();
                    break;
                }
            }
        }
    });

    let selected_key = provider_name.unwrap_or(&cfg.routing.default);
    if cfg
        .providers
        .get(selected_key)
        .is_some_and(|p| p.preview_before_send)
    {
        eprintln!(
            "warn: providers.{selected_key}.preview_before_send is enabled, but interactive pre-send preview is scheduled for M09."
        );
    }
    let is_local_managed = cfg
        .providers
        .get(selected_key)
        .map(|p| p.provider_type == "local-engine")
        .unwrap_or_else(|| selected_key == "local" && cfg.engine.mode == "managed");
    if is_local_managed && cfg.engine.mode == "managed" {
        let res = local_cmds::run_local_engine_task(
            paths,
            workspace,
            cfg,
            task,
            model_override,
            max_steps_override,
            mode_override,
            approval.as_ref(),
            json_out,
            prior_messages,
            cancel_token,
        )
        .await;
        ctrlc_task.abort();
        return res;
    }

    let provider = build_provider(cfg, provider_name, model_override)?;
    let tools = ToolRegistry::with_builtins();
    let sessions = SessionStore::new(&paths.data);

    let audit_dir = paths.state.join("audit");
    let audit_log = AuditLog::open(&audit_dir).map_err(|err| {
        anyhow::anyhow!(
            "Could not open audit log at '{}'.\nWhy: {err}\nTry: run `kodai audit verify` or check directory permissions.",
            audit_dir.display()
        )
    })?;
    let ram_mb = match cfg.budget.ram_mb {
        AutoOrU64::Auto => None,
        AutoOrU64::Fixed(mb) => Some(mb),
    };
    let agent = AgentLoop::new(&provider, &tools, approval.as_ref(), Some(&sessions))
        .with_budget(budget_from_config(cfg, max_steps_override))
        .with_ram_budget_mb(ram_mb)
        .with_local_only(cfg.general.local_only)
        .with_allow_cloud_fallback(cfg.routing.allow_cloud_fallback)
        .with_audit_log(&audit_log);
    let outcome_res = agent
        .run(
            &AgentConfig {
                workspace: workspace.to_path_buf(),
                mode: mode_override.unwrap_or(cfg.general.mode),
                max_steps: max_steps_override.unwrap_or(cfg.budget.max_steps),
                cancellation: cancel_token,
            },
            task,
            prior_messages,
        )
        .await;
    ctrlc_task.abort();
    let outcome = outcome_res?;

    if json_out {
        let payload = serde_json::json!({
            "session_id": outcome.session_id,
            "finished": outcome.finished,
            "steps": outcome.steps,
            "checkpoint_id": outcome.checkpoint_id,
            "summary": outcome.summary,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        println!("{}", outcome.summary);
        println!(
            "\n[session: {} | steps: {} | checkpoint: {}]",
            outcome.session_id,
            outcome.steps,
            outcome.checkpoint_id.as_deref().unwrap_or("none")
        );
    }

    Ok(if outcome.finished { 0 } else { 4 })
}

/// Build a [`kodai_safety::Budget`] from effective [`Config`].
pub(crate) fn budget_from_config(cfg: &Config, max_steps_override: Option<u32>) -> Budget {
    Budget {
        max_steps: max_steps_override.unwrap_or(cfg.budget.max_steps),
        max_tokens: cfg.budget.max_tokens,
        max_wall_clock: Duration::from_secs(u64::from(cfg.budget.max_minutes).saturating_mul(60)),
        max_files_changed: cfg.budget.max_files_changed,
        ..Budget::default()
    }
}

#[cfg(unix)]
async fn wait_terminate_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    if let Ok(mut sig) = signal(SignalKind::terminate()) {
        sig.recv().await;
    } else {
        std::future::pending::<()>().await;
    }
}

#[cfg(not(unix))]
async fn wait_terminate_signal() {
    std::future::pending::<()>().await;
}

/// Return true if `url` targets a loopback HTTP(S) host (delegated to `kodai_providers`).
pub(crate) fn is_loopback_endpoint(url: &str) -> bool {
    is_loopback_url(url)
}

fn build_provider(
    cfg: &Config,
    provider_name: Option<&str>,
    model_override: Option<&str>,
) -> Result<OpenAiCompatProvider> {
    let key = provider_name.unwrap_or(&cfg.routing.default);
    let p_cfg = cfg.providers.get(key);

    if let Some(p) = p_cfg {
        if matches!(p.provider_type.as_str(), "anthropic" | "gemini") {
            bail!(
                "Provider type '{}' for '{key}' is not implemented yet (scheduled for M09).\nTry: configure an `openai-compatible` or `local-engine` provider.",
                p.provider_type
            );
        }
    }

    let base_url = p_cfg
        .and_then(|p| p.base_url.clone())
        .or_else(|| std::env::var("KODAI_BASE_URL").ok())
        .unwrap_or_else(|| "http://127.0.0.1:11434/v1".to_string());

    if cfg.general.local_only && !is_loopback_endpoint(&base_url) {
        bail!(
            "Refusing external provider endpoint '{base_url}' because `general.local_only = true`.\n\
             Try: use a local/loopback provider or disable `local_only` explicitly."
        );
    }

    let model = model_override
        .map(str::to_string)
        .or_else(|| p_cfg.map(|p| p.model.clone()).filter(|m| !m.is_empty()))
        .or_else(|| std::env::var("KODAI_MODEL").ok())
        .unwrap_or_else(|| "qwen2.5-coder:7b".to_string());

    let api_key = match std::env::var("KODAI_API_KEY")
        .ok()
        .filter(|s| !s.is_empty())
    {
        Some(k) => Some(k),
        None => match p_cfg.and_then(|p| p.api_key_ref.as_deref()) {
            Some(r) if r.starts_with("keychain:") => {
                bail!(
                    "OS keychain lookup ('{r}') is not implemented yet.\n\
                     Try: set `KODAI_API_KEY` or change `api_key_ref` to `env:<VAR_NAME>`."
                );
            }
            Some(r) => r
                .strip_prefix("env:")
                .and_then(|var| std::env::var(var).ok()),
            None => None,
        },
    };

    let is_local = is_loopback_endpoint(&base_url);
    let provider = OpenAiCompatProvider::new(OpenAiCompatConfig {
        id: key.to_string(),
        base_url,
        api_key,
        model: model.clone(),
        capabilities: CapabilityProfile {
            model,
            is_local,
            ..CapabilityProfile::default()
        },
        ..OpenAiCompatConfig::default()
    })?;
    Ok(provider)
}

async fn run_session_action(
    action: SessionAction,
    paths: &Paths,
    workspace: Option<&Path>,
    portable: bool,
) -> Result<i32> {
    let store = SessionStore::new(&paths.data);
    match action {
        SessionAction::List { json } => {
            let list = store.list()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&list)?);
            } else if list.is_empty() {
                println!("No saved sessions.");
            } else {
                for s in list {
                    println!("{} | {} | {}", s.id, s.outcome, s.goal);
                }
            }
            Ok(0)
        }
        SessionAction::Resume {
            id,
            prompt,
            yes_policy,
        } => {
            let prev = store.load(&id)?;
            let ws = workspace.unwrap_or(&prev.workspace);
            let cfg = load_effective(paths, Some(ws), portable)?;
            run_task(
                paths,
                ws,
                &cfg,
                &prompt,
                None,
                None,
                None,
                None,
                yes_policy.as_deref(),
                false,
                Some(prev.messages),
            )
            .await
        }
    }
}

fn run_config_action(
    action: ConfigAction,
    paths: &Paths,
    workspace: Option<&Path>,
    portable: bool,
) -> Result<i32> {
    match action {
        ConfigAction::Path { json } => {
            if json {
                let payload = serde_json::json!({
                    "config": paths.config,
                    "data": paths.data,
                    "cache": paths.cache,
                    "state": paths.state,
                    "runtime": paths.runtime,
                    "repo_dir": paths.repo_dir,
                    "portable": paths.portable,
                    "global_config_file": paths.global_config_file(),
                });
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else {
                println!("config:   {}", paths.config.display());
                println!("data:     {}", paths.data.display());
                println!("cache:    {}", paths.cache.display());
                println!("state:    {}", paths.state.display());
                println!("runtime:  {}", paths.runtime.display());
                if let Some(repo) = &paths.repo_dir {
                    println!("repo_dir: {}", repo.display());
                }
                println!("portable: {}", paths.portable);
            }
            Ok(0)
        }
        ConfigAction::Show { json } => {
            let cfg = load_effective(paths, workspace, portable)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&cfg)?);
            } else {
                println!("{cfg:#?}");
            }
            Ok(0)
        }
        ConfigAction::Validate => {
            let _cfg = load_effective(paths, workspace, portable)?;
            println!("Configuration is valid.");
            Ok(0)
        }
    }
}

fn run_audit_action(action: AuditAction, paths: &Paths) -> Result<i32> {
    let audit_dir = paths.state.join("audit");
    match action {
        AuditAction::Show { since, json } => {
            let records = read_audit_records(&audit_dir, since)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&records)?);
            } else if records.is_empty() {
                println!("No audit records found in '{}'.", audit_dir.display());
            } else {
                for r in records {
                    println!(
                        "[seq={}] ts={} session={} {:?}",
                        r.seq, r.timestamp_secs, r.session_id, r.event
                    );
                }
            }
            Ok(0)
        }
        AuditAction::Verify { json } => {
            let report = verify_audit_dir(&audit_dir)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else if report.valid {
                println!(
                    "Audit chain verified: {} records across {} file(s).",
                    report.records_verified, report.files_checked
                );
            } else {
                eprintln!(
                    "Audit chain verification FAILED: {}",
                    report.error.as_deref().unwrap_or("unknown error")
                );
            }
            Ok(if report.valid { 0 } else { 1 })
        }
    }
}

fn load_effective(paths: &Paths, workspace: Option<&Path>, portable: bool) -> Result<Config> {
    let env = EnvOverrides::from_env()?;
    let cli = CliOverrides {
        portable: if portable { Some(true) } else { None },
        ..CliOverrides::default()
    };
    let cfg = kodai_core::config::load(paths, workspace, &env, &cli)?;
    Ok(cfg)
}
