//! Doctor probe registry and M00 baseline system probes.

use std::path::PathBuf;
use std::process::Command;

use kodai_core::{CliOverrides, EnvOverrides, Paths};
use kodai_providers::{HealthStatus, LlmProvider, OpenAiCompatConfig, OpenAiCompatProvider};
use serde::Serialize;
use sysinfo::System;

/// Status of an individual doctor probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProbeStatus {
    /// Probe succeeded.
    Ok,
    /// Non-fatal issue or missing optional capability.
    Warn,
    /// Fatal or broken requirement.
    Fail,
    /// Capability unsupported on this platform.
    Unsupported,
}

/// Output of a single probe.
#[derive(Debug, Clone, Serialize)]
pub struct ProbeResult {
    /// Probe name.
    pub name: &'static str,
    /// Probe status.
    pub status: ProbeStatus,
    /// Human-readable detail.
    pub detail: String,
    /// Optional remediation hint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

/// Shared context passed to all doctor probes.
#[derive(Debug, Clone)]
pub struct ProbeCtx {
    /// Resolved Kodai paths.
    pub paths: Paths,
    /// Optional workspace root.
    pub workspace: Option<PathBuf>,
    /// Whether to probe configured provider endpoints (opt-in network call).
    pub check_providers: bool,
}

/// Trait implemented by every `kodai doctor` diagnostic probe.
pub trait Probe {
    /// Short identifier for the probe.
    fn name(&self) -> &'static str;
    /// Run the probe and return its result.
    fn run(&self, ctx: &ProbeCtx) -> ProbeResult;
}

/// Complete doctor report.
#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    /// Kodai version.
    pub version: String,
    /// Individual probe results.
    pub probes: Vec<ProbeResult>,
}

impl DoctorReport {
    /// Return true if any probe reported [`ProbeStatus::Fail`].
    #[must_use]
    pub fn has_failures(&self) -> bool {
        self.probes.iter().any(|p| p.status == ProbeStatus::Fail)
    }
}

/// Run all registered M00/M01 probes.
#[must_use]
pub async fn run_all(ctx: &ProbeCtx) -> DoctorReport {
    let probes: Vec<Box<dyn Probe>> = vec![
        Box::new(OsArchProbe),
        Box::new(ShellProbe),
        Box::new(GitProbe),
        Box::new(RamProbe),
        Box::new(CpuProbe),
        Box::new(ConfigProbe),
        Box::new(WritableDirsProbe),
    ];

    let mut results: Vec<ProbeResult> = probes.into_iter().map(|p| p.run(ctx)).collect();
    if ctx.check_providers {
        results.push(probe_default_provider(ctx).await);
    }
    DoctorReport {
        version: crate::version_string(),
        probes: results,
    }
}

async fn probe_default_provider(_ctx: &ProbeCtx) -> ProbeResult {
    let base_url = std::env::var("KODAI_BASE_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:11434/v1".to_string());
    let model = std::env::var("KODAI_MODEL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "qwen2.5-coder:7b".to_string());
    let Ok(provider) = OpenAiCompatProvider::new(OpenAiCompatConfig {
        base_url: base_url.clone(),
        model,
        ..OpenAiCompatConfig::default()
    }) else {
        return ProbeResult {
            name: "providers",
            status: ProbeStatus::Fail,
            detail: format!("failed to initialize provider client for {base_url}"),
            fix: Some("Check KODAI_BASE_URL and TLS configuration.".to_string()),
        };
    };

    match provider.health().await {
        HealthStatus::Healthy { detail } => ProbeResult {
            name: "providers",
            status: ProbeStatus::Ok,
            detail,
            fix: None,
        },
        HealthStatus::Degraded { reason } => ProbeResult {
            name: "providers",
            status: ProbeStatus::Warn,
            detail: reason,
            fix: Some("Verify API key and endpoint /v1/models support.".to_string()),
        },
        HealthStatus::Unreachable { reason } => ProbeResult {
            name: "providers",
            status: ProbeStatus::Warn,
            detail: reason,
            fix: Some("Start your local LLM server (Ollama/LM Studio/llama.cpp) or configure a cloud provider.".to_string()),
        },
    }
}

/// Print a human-readable doctor report to stdout.
pub fn print_human(report: &DoctorReport) {
    println!("kodai doctor — {}", report.version);
    println!("{}", "-".repeat(56));
    for p in &report.probes {
        let tag = match p.status {
            ProbeStatus::Ok => "[OK]",
            ProbeStatus::Warn => "[WARN]",
            ProbeStatus::Fail => "[FAIL]",
            ProbeStatus::Unsupported => "[UNSUPPORTED]",
        };
        println!("{tag:<13} {:<16} {}", p.name, p.detail);
        if let Some(fix) = &p.fix {
            println!("              fix: {fix}");
        }
    }
}

struct OsArchProbe;
impl Probe for OsArchProbe {
    fn name(&self) -> &'static str {
        "os_arch"
    }

    fn run(&self, _ctx: &ProbeCtx) -> ProbeResult {
        let os_name = System::long_os_version().unwrap_or_else(|| std::env::consts::OS.to_string());
        ProbeResult {
            name: self.name(),
            status: ProbeStatus::Ok,
            detail: format!(
                "{os_name} ({}/{})",
                std::env::consts::OS,
                std::env::consts::ARCH
            ),
            fix: None,
        }
    }
}

struct ShellProbe;
impl Probe for ShellProbe {
    fn name(&self) -> &'static str {
        "shell"
    }

    fn run(&self, _ctx: &ProbeCtx) -> ProbeResult {
        let detected = if cfg!(windows) {
            std::env::var("ComSpec")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "powershell/cmd".to_string())
        } else {
            std::env::var("SHELL")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "unknown".to_string())
        };

        let status = if detected == "unknown" {
            ProbeStatus::Warn
        } else {
            ProbeStatus::Ok
        };
        ProbeResult {
            name: self.name(),
            status,
            detail: detected,
            fix: None,
        }
    }
}

struct GitProbe;
impl Probe for GitProbe {
    fn name(&self) -> &'static str {
        "git"
    }

    fn run(&self, _ctx: &ProbeCtx) -> ProbeResult {
        match Command::new("git").arg("--version").output() {
            Ok(out) if out.status.success() => {
                let ver = String::from_utf8_lossy(&out.stdout).trim().to_string();
                ProbeResult {
                    name: self.name(),
                    status: ProbeStatus::Ok,
                    detail: ver,
                    fix: None,
                }
            }
            _ => ProbeResult {
                name: self.name(),
                status: ProbeStatus::Warn,
                detail: "git not found on PATH".to_string(),
                fix: Some("Install git for checkpoint and shadow-worktree features.".to_string()),
            },
        }
    }
}

struct RamProbe;
impl Probe for RamProbe {
    fn name(&self) -> &'static str {
        "ram"
    }

    fn run(&self, _ctx: &ProbeCtx) -> ProbeResult {
        let mut sys = System::new();
        sys.refresh_memory();
        let total_mb = sys.total_memory() / (1024 * 1024);
        let avail_mb = sys.available_memory() / (1024 * 1024);
        ProbeResult {
            name: self.name(),
            status: ProbeStatus::Ok,
            detail: format!("{avail_mb} MiB available / {total_mb} MiB total"),
            fix: None,
        }
    }
}

struct CpuProbe;
impl Probe for CpuProbe {
    fn name(&self) -> &'static str {
        "cpu"
    }

    fn run(&self, _ctx: &ProbeCtx) -> ProbeResult {
        let mut sys = System::new();
        sys.refresh_cpu_all();
        let cores = sys.cpus().len();
        let brand = sys
            .cpus()
            .first()
            .map(|c| c.brand().trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| std::env::consts::ARCH.to_string());
        ProbeResult {
            name: self.name(),
            status: ProbeStatus::Ok,
            detail: format!("{cores} logical core(s) — {brand}"),
            fix: None,
        }
    }
}

struct ConfigProbe;
impl Probe for ConfigProbe {
    fn name(&self) -> &'static str {
        "config"
    }

    fn run(&self, ctx: &ProbeCtx) -> ProbeResult {
        let env = match EnvOverrides::from_env() {
            Ok(e) => e,
            Err(err) => {
                return ProbeResult {
                    name: self.name(),
                    status: ProbeStatus::Fail,
                    detail: err.to_string(),
                    fix: Some("Fix invalid KODAI_* environment variables.".to_string()),
                };
            }
        };
        match kodai_core::config::load(
            &ctx.paths,
            ctx.workspace.as_deref(),
            &env,
            &CliOverrides::default(),
        ) {
            Ok(_) => ProbeResult {
                name: self.name(),
                status: ProbeStatus::Ok,
                detail: format!(
                    "valid (global: {})",
                    ctx.paths.global_config_file().display()
                ),
                fix: None,
            },
            Err(err) => ProbeResult {
                name: self.name(),
                status: ProbeStatus::Fail,
                detail: err.to_string(),
                fix: Some(
                    "Run `kodai config validate` to inspect configuration errors.".to_string(),
                ),
            },
        }
    }
}

struct WritableDirsProbe;
impl Probe for WritableDirsProbe {
    fn name(&self) -> &'static str {
        "dirs"
    }

    fn run(&self, ctx: &ProbeCtx) -> ProbeResult {
        let dirs = [
            ("config", &ctx.paths.config),
            ("data", &ctx.paths.data),
            ("cache", &ctx.paths.cache),
            ("state", &ctx.paths.state),
        ];
        for (label, dir) in dirs {
            if let Err(err) = std::fs::create_dir_all(dir) {
                return ProbeResult {
                    name: self.name(),
                    status: ProbeStatus::Fail,
                    detail: format!("{label} dir '{}' is not writable: {err}", dir.display()),
                    fix: Some(format!(
                        "Check permissions or override via KODAI_{}_DIR.",
                        label.to_ascii_uppercase()
                    )),
                };
            }
        }
        ProbeResult {
            name: self.name(),
            status: ProbeStatus::Ok,
            detail: format!("all core dirs writable (portable={})", ctx.paths.portable),
            fix: None,
        }
    }
}
