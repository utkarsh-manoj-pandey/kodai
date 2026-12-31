//! Doctor probe registry and M00 baseline system probes.

use std::path::PathBuf;
use std::process::Command;

use kodai_core::{CliOverrides, EnvOverrides, Paths};
use kodai_engine::{
    probe_hardware, recommend_backend, BackendKind, EngineFlags, EngineManager, HardwareReport,
};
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
    /// Whether to print detailed GPU / backend diagnostics (`--gpu`).
    pub check_gpu: bool,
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
    /// Optional detailed GPU/hardware report (`--gpu`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu: Option<GpuSummary>,
}

/// Detailed GPU hardware + backend recommendation summary (`kodai doctor --gpu`).
#[derive(Debug, Clone, Serialize)]
pub struct GpuSummary {
    /// Probed hardware devices, RAM/CPU, and GPU doctor rules.
    pub hardware: HardwareReport,
    /// Installed managed backends.
    pub installed_backends: Vec<BackendKind>,
    /// Recommended backend.
    pub recommended_backend: BackendKind,
}

impl DoctorReport {
    /// Return true if any probe reported [`ProbeStatus::Fail`].
    #[must_use]
    pub fn has_failures(&self) -> bool {
        self.probes.iter().any(|p| p.status == ProbeStatus::Fail)
    }
}

/// Run all registered M00-M03 probes.
#[must_use]
pub async fn run_all(ctx: &ProbeCtx) -> DoctorReport {
    let mgr = EngineManager::new(&ctx.paths.data, &ctx.paths.cache);
    let resolved_engine = mgr.resolve_engine(None, true).ok();
    let engine_bin = resolved_engine.as_ref().map(|r| r.binary.clone());
    let hardware = probe_hardware(engine_bin.as_deref());
    let installed_backends: Vec<BackendKind> = mgr
        .load_registry()
        .map(|r| r.installed.into_iter().map(|e| e.backend).collect())
        .unwrap_or_default();
    let recommended_backend =
        recommend_backend(&hardware.devices, &installed_backends, std::env::consts::OS);

    let mut sys = System::new();
    sys.refresh_memory();
    sys.refresh_cpu_all();
    let ram_total_mb = sys.total_memory() / (1024 * 1024);
    let ram_avail_mb = sys.available_memory() / (1024 * 1024);
    let cpu_cores = sys.cpus().len();
    let cpu_brand = sys
        .cpus()
        .first()
        .map(|c| c.brand().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| std::env::consts::ARCH.to_string());

    let probes: Vec<Box<dyn Probe>> = vec![
        Box::new(OsArchProbe),
        Box::new(ShellProbe),
        Box::new(GitProbe),
        Box::new(RamProbe {
            total_mb: ram_total_mb,
            avail_mb: ram_avail_mb,
        }),
        Box::new(CpuProbe {
            cores: cpu_cores,
            brand: cpu_brand,
        }),
        Box::new(EngineProbe {
            resolved: resolved_engine,
        }),
        Box::new(GpuProbe {
            hardware: hardware.clone(),
            recommended_backend,
        }),
        Box::new(IndexProbe),
        Box::new(GovernorProbe),
        Box::new(ConfigProbe),
        Box::new(WritableDirsProbe),
    ];

    let mut results: Vec<ProbeResult> = probes.into_iter().map(|p| p.run(ctx)).collect();
    if ctx.check_providers {
        results.push(probe_default_provider(ctx).await);
    }
    let gpu = if ctx.check_gpu {
        Some(GpuSummary {
            hardware,
            installed_backends,
            recommended_backend,
        })
    } else {
        None
    };

    DoctorReport {
        version: crate::version_string(),
        probes: results,
        gpu,
    }
}

async fn probe_default_provider(ctx: &ProbeCtx) -> ProbeResult {
    let env = EnvOverrides::from_env().unwrap_or_default();
    let cfg = kodai_core::config::load(
        &ctx.paths,
        ctx.workspace.as_deref(),
        &env,
        &CliOverrides::default(),
    )
    .ok();
    let default_key = cfg
        .as_ref()
        .map(|c| c.routing.default.as_str())
        .unwrap_or("local");
    let p_cfg = cfg.as_ref().and_then(|c| c.providers.get(default_key));
    let local_only = cfg.as_ref().is_some_and(|c| c.general.local_only);

    let base_url = p_cfg
        .and_then(|p| p.base_url.clone())
        .or_else(|| {
            std::env::var("KODAI_BASE_URL")
                .ok()
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "http://127.0.0.1:11434/v1".to_string());
    if local_only && !crate::is_loopback_endpoint(&base_url) {
        return ProbeResult {
            name: "providers",
            status: ProbeStatus::Warn,
            detail: format!(
                "skipped probing external endpoint '{base_url}' because general.local_only = true"
            ),
            fix: Some("Configure a local provider or disable local_only.".to_string()),
        };
    }

    let model = p_cfg
        .map(|p| p.model.clone())
        .filter(|m| !m.is_empty())
        .or_else(|| std::env::var("KODAI_MODEL").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "qwen2.5-coder:7b".to_string());
    if let Some(p) = p_cfg {
        if matches!(p.provider_type.as_str(), "anthropic" | "gemini") {
            return ProbeResult {
                name: "providers",
                status: ProbeStatus::Unsupported,
                detail: format!(
                    "provider type '{}' for '{default_key}' is not implemented yet (scheduled for M09)",
                    p.provider_type
                ),
                fix: Some("Use an `openai-compatible` or `local-engine` provider.".to_string()),
            };
        }
        if p.api_key_ref
            .as_deref()
            .is_some_and(|r| r.starts_with("keychain:"))
            && std::env::var("KODAI_API_KEY")
                .ok()
                .filter(|s| !s.is_empty())
                .is_none()
        {
            return ProbeResult {
                name: "providers",
                status: ProbeStatus::Warn,
                detail: format!(
                    "OS keychain lookup for '{default_key}' is not implemented yet (scheduled for M09)"
                ),
                fix: Some("Set `KODAI_API_KEY` or change `api_key_ref` to `env:<VAR_NAME>`.".to_string()),
            };
        }
    }

    let api_key = std::env::var("KODAI_API_KEY")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            p_cfg
                .and_then(|p| p.api_key_ref.as_deref())
                .and_then(|r| r.strip_prefix("env:"))
                .and_then(|var| std::env::var(var).ok())
        });
    let Ok(provider) = OpenAiCompatProvider::new(OpenAiCompatConfig {
        id: default_key.to_string(),
        base_url: base_url.clone(),
        api_key,
        model,
        ..OpenAiCompatConfig::default()
    }) else {
        return ProbeResult {
            name: "providers",
            status: ProbeStatus::Fail,
            detail: format!("failed to initialize provider client for {base_url}"),
            fix: Some(
                "Check provider base_url / KODAI_BASE_URL and TLS configuration.".to_string(),
            ),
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
    if let Some(gpu) = &report.gpu {
        println!("\nGPU & Backend Details");
        println!("{}", "-".repeat(56));
        println!("Recommended backend: {}", gpu.recommended_backend);
        println!(
            "Installed backends:  {}",
            if gpu.installed_backends.is_empty() {
                "none (system PATH fallback if available)".to_string()
            } else {
                gpu.installed_backends
                    .iter()
                    .map(|b| b.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        );
        if gpu.hardware.devices.is_empty() {
            println!("Detected devices:    (none)");
        } else {
            for dev in &gpu.hardware.devices {
                let vram = match (dev.vram_total_mb, dev.vram_free_mb) {
                    (Some(t), Some(f)) => format!(" ({f} / {t} MiB free)"),
                    (Some(t), None) => format!(" ({t} MiB)"),
                    _ => String::new(),
                };
                let sw = if dev.is_software {
                    " [software renderer]"
                } else {
                    ""
                };
                println!("  - {}: {}{vram}{sw}", dev.backend, dev.name);
            }
        }
        for diag in &gpu.hardware.diagnostics {
            println!("Diagnostic [{}]: {}", diag.id, diag.cause);
            println!("  fix: {}", diag.fix);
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

struct RamProbe {
    total_mb: u64,
    avail_mb: u64,
}
impl Probe for RamProbe {
    fn name(&self) -> &'static str {
        "ram"
    }

    fn run(&self, _ctx: &ProbeCtx) -> ProbeResult {
        ProbeResult {
            name: self.name(),
            status: ProbeStatus::Ok,
            detail: format!(
                "{} MiB available / {} MiB total",
                self.avail_mb, self.total_mb
            ),
            fix: None,
        }
    }
}

struct CpuProbe {
    cores: usize,
    brand: String,
}
impl Probe for CpuProbe {
    fn name(&self) -> &'static str {
        "cpu"
    }

    fn run(&self, _ctx: &ProbeCtx) -> ProbeResult {
        ProbeResult {
            name: self.name(),
            status: ProbeStatus::Ok,
            detail: format!("{} logical core(s) — {}", self.cores, self.brand),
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
            ("runtime", &ctx.paths.runtime),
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
            let probe_file = dir.join(format!(".kodai-write-test-{}", std::process::id()));
            let writable = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&probe_file)
                .and_then(|_| std::fs::remove_file(&probe_file));
            if let Err(err) = writable {
                let _ = std::fs::remove_file(&probe_file);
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

struct EngineProbe {
    resolved: Option<kodai_engine::ResolvedEngine>,
}
impl Probe for EngineProbe {
    fn name(&self) -> &'static str {
        "engine"
    }

    fn run(&self, _ctx: &ProbeCtx) -> ProbeResult {
        match &self.resolved {
            Some(resolved) => match EngineFlags::verify_help(&resolved.binary) {
                Ok(flags) => ProbeResult {
                    name: self.name(),
                    status: ProbeStatus::Ok,
                    detail: format!(
                        "{} ({}, {}, {} flags verified)",
                        resolved.binary.display(),
                        if resolved.managed { "managed" } else { "system" },
                        resolved.version,
                        flags.len()
                    ),
                    fix: None,
                },
                Err(err) => ProbeResult {
                    name: self.name(),
                    status: ProbeStatus::Fail,
                    detail: err.to_string(),
                    fix: Some("Run `kodai engine install cpu` to install a pinned engine build.".to_string()),
                },
            },
            None => ProbeResult {
                name: self.name(),
                status: ProbeStatus::Warn,
                detail: "no managed engine or `llama-server` on PATH".to_string(),
                fix: Some("Run `kodai engine install cpu` (or `vulkan` / `metal`) or install `llama-server`.".to_string()),
            },
        }
    }
}

struct GpuProbe {
    hardware: HardwareReport,
    recommended_backend: BackendKind,
}
impl Probe for GpuProbe {
    fn name(&self) -> &'static str {
        "gpu"
    }

    fn run(&self, _ctx: &ProbeCtx) -> ProbeResult {
        let hw_gpu_count = self
            .hardware
            .devices
            .iter()
            .filter(|d| !d.is_software && d.backend != BackendKind::Cpu)
            .count();
        let detail = if hw_gpu_count > 0 {
            format!(
                "{hw_gpu_count} accelerated device(s) detected; recommended backend: {}",
                self.recommended_backend
            )
        } else {
            format!(
                "no accelerated GPU device detected; using {} fallback",
                self.recommended_backend
            )
        };
        let fix = if self.hardware.diagnostics.is_empty() {
            None
        } else {
            Some(
                self.hardware
                    .diagnostics
                    .iter()
                    .map(|d| format!("[{}] {}", d.id, d.fix))
                    .collect::<Vec<_>>()
                    .join("; "),
            )
        };
        let status = if self.hardware.diagnostics.is_empty() {
            ProbeStatus::Ok
        } else {
            ProbeStatus::Warn
        };
        ProbeResult {
            name: self.name(),
            status,
            detail,
            fix,
        }
    }
}

struct IndexProbe;
impl Probe for IndexProbe {
    fn name(&self) -> &'static str {
        "index"
    }

    fn run(&self, ctx: &ProbeCtx) -> ProbeResult {
        let langs: Vec<&str> = kodai_index::compiled_languages()
            .into_iter()
            .map(kodai_index::LanguageId::as_str)
            .collect();
        let db_note = ctx
            .workspace
            .as_ref()
            .map(|ws| ws.join(".kodai").join("index.db"))
            .filter(|p| p.exists())
            .and_then(|p| kodai_index::IndexStore::open(&p).ok())
            .and_then(|s| s.stats().ok())
            .map(|st| format!("; {} files / {} symbols indexed", st.files, st.symbols))
            .unwrap_or_else(|| "; no workspace index built yet".to_string());
        ProbeResult {
            name: self.name(),
            status: ProbeStatus::Ok,
            detail: format!("grammars: [{}]{db_note}", langs.join(", ")),
            fix: None,
        }
    }
}

struct GovernorProbe;
impl Probe for GovernorProbe {
    fn name(&self) -> &'static str {
        "ram_governor"
    }

    fn run(&self, _ctx: &ProbeCtx) -> ProbeResult {
        use kodai_governor::{Budget, Governor, MemorySource, SysinfoMemorySource};
        let mut src = SysinfoMemorySource::new(None);
        let snap = src.snapshot();
        let budget = Budget::compute_auto(snap.sys_total, snap.sys_available, false);
        let mut gov = Governor::new(src, budget, 4096);
        let _actions = gov.tick();
        let budget_mb = budget.ram_bytes / (1024 * 1024);
        let agent_mb = snap.rss_agent / (1024 * 1024);
        let rss_mode = if snap.rss_supported {
            "pid-rss+sys"
        } else {
            "sys-available-only"
        };
        ProbeResult {
            name: self.name(),
            status: if snap.rss_supported {
                ProbeStatus::Ok
            } else {
                ProbeStatus::Warn
            },
            detail: format!(
                "state={:?}, auto_budget={budget_mb} MiB, agent_rss={agent_mb} MiB, mode={rss_mode}",
                gov.state()
            ),
            fix: if snap.rss_supported {
                None
            } else {
                Some("Per-process RSS unavailable; Governor degraded to system-available-only mode.".to_string())
            },
        }
    }
}
