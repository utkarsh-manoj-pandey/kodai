//! Kodai CLI library: command dispatch and `doctor` probe registry.

#![forbid(unsafe_code)]

pub mod doctor;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use kodai_core::{
    init_logging, CliOverrides, Config, EnvOverrides, LogConfig, LogFormat, PathEnvOverrides,
    PathOpts, Paths,
};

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

/// Top-level CLI subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Diagnose environment, OS, RAM, CPU, git, config, and directories.
    Doctor {
        /// Output diagnostics as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Inspect and validate Kodai configuration.
    Config {
        /// Config action.
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Print version information.
    #[command(hide = true)]
    Version,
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
pub fn run(cli: Cli) -> Result<i32> {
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
    let _log_guard = init_logging(&log_cfg).ok();

    match cli.command {
        Some(Command::Doctor { json }) => {
            let ctx = doctor::ProbeCtx { paths, workspace };
            let report = doctor::run_all(&ctx);
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                doctor::print_human(&report);
            }
            Ok(if report.has_failures() { 1 } else { 0 })
        }
        Some(Command::Config { action }) => {
            run_config_action(action, &paths, workspace.as_deref(), cli.portable)
        }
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

fn run_config_action(
    action: ConfigAction,
    paths: &Paths,
    workspace: Option<&std::path::Path>,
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

fn load_effective(
    paths: &Paths,
    workspace: Option<&std::path::Path>,
    portable: bool,
) -> Result<Config> {
    let env = EnvOverrides::from_env()?;
    let cli = CliOverrides {
        portable: if portable { Some(true) } else { None },
        ..CliOverrides::default()
    };
    let cfg = kodai_core::config::load(paths, workspace, &env, &cli)?;
    Ok(cfg)
}
