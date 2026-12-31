//! Handlers for `kodai engine`, `kodai models`, `kodai tune`, and managed local runs.

use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use kodai_core::config::{AutoOrU64, BackendPreference};
use kodai_core::{AgentConfig, AgentLoop, ApprovalHandler, Config, Mode, Paths, SessionStore};
use kodai_engine::{
    backend_impl, benchmark_provider, find_system_llama_server, install_asset, now_unix_secs,
    probe_hardware, recommend_backend, BackendCapability, BackendKind, BackendProfile,
    EngineManager, EngineManifest, EngineParams, EngineSupervisor, IdleUnloader, KvCacheStore,
    LocalEngineConfig, LocalEngineProvider, SupervisorConfig,
};
use kodai_ledger::AuditLog;
use kodai_models::{
    parse_gguf_file, pull_model, recommend, GgufMetadata, ModelRecord, ModelRegistry,
};
use kodai_providers::Message;
use kodai_tools::ToolRegistry;
use tokio_util::sync::CancellationToken;

use crate::{EngineAction, ModelsAction};

/// Dispatch `kodai engine <action>`.
pub async fn run_engine_action(action: EngineAction, paths: &Paths) -> Result<i32> {
    let mgr = EngineManager::new(&paths.data, &paths.cache);
    let manifest = EngineManifest::load_default()?;
    match action {
        EngineAction::List { json } => {
            let reg = mgr.load_registry()?;
            let sys_bin = find_system_llama_server();
            let os = std::env::consts::OS;
            let backends: Vec<_> = BackendKind::all()
                .into_iter()
                .map(|b| {
                    let cap = backend_impl(b).capability(os);
                    let installed = reg.installed.iter().any(|e| e.backend == b);
                    let active = reg.active_backend == Some(b);
                    serde_json::json!({
                        "backend": b.as_str(),
                        "capability": cap,
                        "installed": installed,
                        "active": active,
                    })
                })
                .collect();
            if json {
                let payload = serde_json::json!({
                    "pinned_version": manifest.pinned_version,
                    "active_backend": reg.active_backend,
                    "installed": reg.installed,
                    "system_llama_server": sys_bin,
                    "backends": backends,
                });
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else {
                println!("Pinned engine version: {}", manifest.pinned_version);
                for b in BackendKind::all() {
                    let cap = backend_impl(b).capability(os);
                    let installed = reg.installed.iter().any(|e| e.backend == b);
                    let active = reg.active_backend == Some(b);
                    let status = match cap {
                        BackendCapability::Supported if active => "installed (active)".to_string(),
                        BackendCapability::Supported if installed => "installed".to_string(),
                        BackendCapability::Supported => "available".to_string(),
                        BackendCapability::UnsupportedInBuild { reason } => {
                            format!("unsupported ({reason})")
                        }
                        BackendCapability::UnavailableOnOs { reason } => {
                            format!("unavailable ({reason})")
                        }
                    };
                    println!("  {:<8} {}", b.as_str(), status);
                }
                if let Some(sys) = sys_bin {
                    println!("System fallback on PATH: {}", sys.display());
                }
            }
            Ok(0)
        }
        EngineAction::Install { backend } => {
            let kind = BackendKind::from_str(&backend)?;
            let cap = backend_impl(kind).capability(std::env::consts::OS);
            if !cap.is_supported() {
                bail!("Backend '{kind}' is not supported on this build/OS: {cap:?}");
            }
            let asset = manifest
                .find_asset(std::env::consts::OS, std::env::consts::ARCH, kind)
                .ok_or_else(|| kodai_engine::EngineError::ManifestMissing {
                    os: std::env::consts::OS.to_string(),
                    arch: std::env::consts::ARCH.to_string(),
                    backend: kind.to_string(),
                })?;
            let client = reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(30))
                .user_agent("kodai")
                .build()?;
            let entry = install_asset(&mgr, &client, asset).await?;
            println!(
                "Installed engine {} ({}) at {}",
                entry.version,
                entry.backend,
                entry.server_binary.display()
            );
            Ok(0)
        }
        EngineAction::Remove { backend, version } => {
            let kind = BackendKind::from_str(&backend)?;
            let count = mgr.remove_backend(kind, version.as_deref())?;
            println!("Removed {count} engine installation(s) for backend '{kind}'.");
            Ok(0)
        }
        EngineAction::Use { backend } => {
            let kind = BackendKind::from_str(&backend)?;
            let active = mgr.use_backend(kind)?;
            println!(
                "Active engine backend set to '{}' ({}, {}).",
                active.backend,
                active.version,
                active.server_binary.display()
            );
            Ok(0)
        }
        EngineAction::Bench { model, json } => run_tune(paths, model.as_deref(), json).await,
    }
}

/// Dispatch `kodai models <action>`.
pub async fn run_models_action(action: ModelsAction, paths: &Paths) -> Result<i32> {
    let reg = ModelRegistry::open_in_data_dir(&paths.data)?;
    let models_dir = paths.data.join("models");

    match action {
        ModelsAction::Pull { spec, yes, sha256 } => {
            let client = reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(30))
                .user_agent("kodai")
                .build()?;
            let rec = pull_model(&client, &reg, &models_dir, &spec, None, sha256, |pre| {
                let size_mb = pre.size_bytes / (1024 * 1024);
                println!("Model:   {}", pre.model_id);
                println!("URL:     {}", pre.url);
                println!("Size:    ~{} MiB ({} bytes)", size_mb, pre.size_bytes);
                if let Some(sha) = &pre.expected_sha256 {
                    println!("SHA-256: {sha}");
                }
                if yes {
                    return Ok(true);
                }
                if !io::stdin().is_terminal() {
                    return Err(kodai_models::ModelError::DownloadCancelled {
                        reason: "non-interactive stdin without `--yes`".to_string(),
                    });
                }
                print!("Proceed with download? [y/N]: ");
                let _ = io::stdout().flush();
                let mut line = String::new();
                if io::stdin().read_line(&mut line).is_err() {
                    return Ok(false);
                }
                Ok(matches!(
                    line.trim().to_ascii_lowercase().as_str(),
                    "y" | "yes"
                ))
            })
            .await?;

            println!(
                "Registered model '{}' ({} bytes, sha256: {}) at {}",
                rec.id,
                rec.size_bytes,
                rec.sha256_hex,
                rec.path.display()
            );
            Ok(0)
        }
        ModelsAction::List { json } => {
            let list = reg.list()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&list)?);
            } else if list.is_empty() {
                println!("No models registered. Run `kodai models pull <hf_repo>[:quant]`.");
            } else {
                for m in list {
                    println!(
                        "{:<36} | {:<8} | {:>6} MiB | ctx={:?} | {}",
                        m.id,
                        m.quant.as_deref().unwrap_or("?"),
                        m.size_bytes / (1024 * 1024),
                        m.ctx_advertised,
                        m.path.display()
                    );
                }
            }
            Ok(0)
        }
        ModelsAction::Rm { id, keep_file } => {
            let removed = reg.remove(&id, !keep_file)?;
            println!(
                "Removed model '{}' ({}).",
                removed.id,
                if keep_file {
                    "kept file"
                } else {
                    "deleted file"
                }
            );
            Ok(0)
        }
        ModelsAction::Info { id_or_path, json } => {
            let (rec, path) = resolve_model_path(&reg, &id_or_path)?;
            let meta = parse_gguf_file(&path)?;
            if json {
                let payload = serde_json::json!({
                    "record": rec,
                    "gguf": meta,
                });
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else {
                println!("Path:          {}", path.display());
                println!(
                    "Architecture:  {}",
                    meta.architecture.as_deref().unwrap_or("unknown")
                );
                println!(
                    "Name:          {}",
                    meta.name.as_deref().unwrap_or("unknown")
                );
                println!(
                    "Quant:         {}",
                    meta.quant_label.as_deref().unwrap_or("unknown")
                );
                println!("Context len:   {:?}", meta.context_length);
                println!("Layers:        {:?}", meta.block_count);
                println!("KV heads:      {:?}", meta.head_count_kv);
                println!("Head dim:      {:?}", meta.head_dim);
                println!(
                    "Chat template: {}",
                    if meta.chat_template.is_some() {
                        "present"
                    } else {
                        "absent"
                    }
                );
                println!("Size:          {} MiB", meta.size_bytes / (1024 * 1024));
                if let Some(r) = rec {
                    println!("SHA-256:       {}", r.sha256_hex);
                }
            }
            Ok(0)
        }
        ModelsAction::Gc {
            keep,
            max_age_days,
            dry_run,
        } => {
            let max_age_secs = max_age_days.map(|d| d * 86_400);
            if dry_run {
                let candidates = reg.gc_candidates(keep, max_age_secs)?;
                if candidates.is_empty() {
                    println!("Dry run: no models eligible for garbage collection.");
                } else {
                    println!(
                        "Dry run: would remove {} model(s) (keep={keep}, max_age_days={max_age_days:?}):",
                        candidates.len()
                    );
                    for c in candidates {
                        println!(
                            "  - {} ({} MiB, {})",
                            c.id,
                            c.size_bytes / (1024 * 1024),
                            if c.path.exists() {
                                "stale"
                            } else {
                                "missing file"
                            }
                        );
                    }
                }
                return Ok(0);
            }
            let removed = reg.gc(keep, max_age_secs, true)?;
            println!("Garbage-collected {} model(s).", removed.len());
            Ok(0)
        }
        ModelsAction::Recommend { id_or_path, json } => {
            let (_rec, path) = resolve_model_path(&reg, &id_or_path)?;
            let meta = parse_gguf_file(&path)?;
            let mgr = EngineManager::new(&paths.data, &paths.cache);
            let engine_bin = mgr.resolve_engine(None, true).ok().map(|r| r.binary);
            let hw = probe_hardware(engine_bin.as_deref());
            let vram_free = hw
                .devices
                .iter()
                .filter(|d| {
                    !d.is_software
                        && d.backend != BackendKind::Cpu
                        && backend_impl(d.backend)
                            .capability_for(std::env::consts::OS, std::env::consts::ARCH)
                            .is_supported()
                })
                .filter_map(|d| d.vram_free_mb.or(d.vram_total_mb))
                .max();
            let rec = recommend(hw.ram_total_mb, hw.ram_available_mb, vram_free, &meta);
            if json {
                println!("{}", serde_json::to_string_pretty(&rec)?);
            } else {
                println!("Recommended ctx_size:      {}", rec.ctx_size);
                println!("Recommended gpu_layers:    {}", rec.ngl);
                println!("Recommended kv_cache_type: {}", rec.kv_cache_type);
                println!(
                    "Estimated footprint:       {} MiB (weights {} + kv {} + overhead)",
                    rec.estimated_total_mb, rec.estimated_weights_mb, rec.estimated_kv_mb
                );
                for n in rec.notes {
                    println!("Note: {n}");
                }
            }
            Ok(0)
        }
    }
}

/// Run `kodai tune` across installed/viable backends and persist `backend_profile.json`.
pub async fn run_tune(paths: &Paths, model_arg: Option<&str>, json_out: bool) -> Result<i32> {
    let mgr = EngineManager::new(&paths.data, &paths.cache);
    let mod_reg = ModelRegistry::open_in_data_dir(&paths.data)?;
    let model_path = match model_arg {
        Some(m) => resolve_model_path(&mod_reg, m)?.1,
        None => {
            let list = mod_reg.list()?;
            let first = list.into_iter().next().ok_or_else(|| {
                anyhow::anyhow!(
                    "No model found to benchmark. Pull a model with `kodai models pull <hf_repo>[:quant]` or pass `--model <path>`."
                )
            })?;
            first.path
        }
    };

    let eng_reg = mgr.load_registry()?;
    let mut candidates = Vec::new();
    for inst in &eng_reg.installed {
        if inst.server_binary.exists() {
            candidates.push((
                inst.backend,
                inst.server_binary.clone(),
                inst.version.clone(),
            ));
        }
    }
    if candidates.is_empty() {
        let resolved = mgr.resolve_engine(None, true)?;
        candidates.push((resolved.backend, resolved.binary, resolved.version));
    }

    let hw = probe_hardware(candidates.first().map(|c| c.1.as_path()));
    let meta = parse_gguf_file(&model_path).ok();
    let vram_free = hw
        .devices
        .iter()
        .filter(|d| !d.is_software)
        .filter_map(|d| d.vram_free_mb.or(d.vram_total_mb))
        .max();
    let rec_ngl = meta
        .as_ref()
        .map(|m| recommend(hw.ram_total_mb, hw.ram_available_mb, vram_free, m).ngl)
        .unwrap_or(0);

    let mut ranked = Vec::new();
    for (backend, bin, _) in &candidates {
        let mut sup_cfg = SupervisorConfig::new(bin.clone(), *backend, model_path.clone());
        sup_cfg.key_dir = Some(paths.runtime.join("engine-keys"));
        if *backend == BackendKind::Cpu {
            sup_cfg.params.gpu_layers = Some(0);
            sup_cfg.params.device = Some("none".to_string());
        } else {
            sup_cfg.params.gpu_layers = Some(rec_ngl);
        }
        let t0 = Instant::now();
        let mut sup = match EngineSupervisor::start(sup_cfg).await {
            Ok(s) => s,
            Err(err) => {
                eprintln!("warn: failed to start engine for backend '{backend}': {err}");
                continue;
            }
        };
        let load_ms = t0.elapsed().as_millis() as u64;
        let provider = LocalEngineProvider::new(LocalEngineConfig::new(
            sup.base_url(),
            sup.api_key().to_string(),
            model_path.display().to_string(),
            4096,
        ))?;
        let dev_name = hw
            .devices
            .iter()
            .find(|d| d.backend == *backend && !d.is_software)
            .map(|d| d.name.clone())
            .unwrap_or_else(|| hw.cpu_brand.clone());
        let res = benchmark_provider(
            &provider,
            *backend,
            dev_name,
            load_ms,
            if *backend == BackendKind::Cpu {
                0
            } else {
                rec_ngl
            },
        )
        .await;
        sup.shutdown();
        match res {
            Ok(entry) => ranked.push(entry),
            Err(err) => eprintln!("warn: benchmark failed for backend '{backend}': {err}"),
        }
    }

    if ranked.is_empty() {
        bail!("No engine backend completed the benchmark successfully.");
    }
    BackendProfile::sort_ranked(&mut ranked);
    let version_label = candidates
        .first()
        .map(|c| c.2.as_str())
        .unwrap_or("unknown");
    let profile = BackendProfile {
        ranked,
        measured_at: now_unix_secs(),
        driver_fingerprint: BackendProfile::compute_fingerprint(&hw.devices, version_label),
    };
    let saved_to = profile.save(&paths.data)?;

    if json_out {
        println!("{}", serde_json::to_string_pretty(&profile)?);
    } else {
        println!("Saved backend profile to {}", saved_to.display());
        for (idx, r) in profile.ranked.iter().enumerate() {
            println!(
                "  {}. {:<8} | {:<28} | pp={:>6.1} tok/s | tg={:>6.1} tok/s | load={}ms | ngl={}",
                idx + 1,
                r.backend,
                r.device_name,
                r.pp_tok_s,
                r.tg_tok_s,
                r.load_ms,
                r.ngl
            );
        }
    }
    Ok(0)
}

/// Run an agent task using a Kodai-managed local `llama-server` sidecar, guaranteeing clean shutdown.
#[allow(clippy::too_many_arguments)]
pub async fn run_local_engine_task(
    paths: &Paths,
    workspace: &Path,
    cfg: &Config,
    task: &str,
    model_override: Option<&str>,
    max_steps_override: Option<u32>,
    mode_override: Option<Mode>,
    approval: &dyn ApprovalHandler,
    json_out: bool,
    prior_messages: Option<Vec<Message>>,
    cancellation: CancellationToken,
) -> Result<i32> {
    let (code, _steps) = run_local_engine_task_with_steps(
        paths,
        workspace,
        cfg,
        task,
        model_override,
        max_steps_override,
        mode_override,
        approval,
        json_out,
        prior_messages,
        cancellation,
    )
    .await?;
    Ok(code)
}

/// Variant of [`run_local_engine_task`] returning `(exit_code, steps_executed)` for eval reporting.
#[allow(clippy::too_many_arguments)]
pub async fn run_local_engine_task_with_steps(
    paths: &Paths,
    workspace: &Path,
    cfg: &Config,
    task: &str,
    model_override: Option<&str>,
    max_steps_override: Option<u32>,
    mode_override: Option<Mode>,
    approval: &dyn ApprovalHandler,
    json_out: bool,
    prior_messages: Option<Vec<Message>>,
    cancellation: CancellationToken,
) -> Result<(i32, u32)> {
    let mod_reg = ModelRegistry::open_in_data_dir(&paths.data)?;
    let model_spec = model_override
        .map(str::to_string)
        .or_else(|| {
            cfg.providers
                .get("local")
                .map(|p| p.model.clone())
                .filter(|m| !m.is_empty())
        })
        .or_else(|| std::env::var("KODAI_MODEL").ok().filter(|m| !m.is_empty()));

    let (model_rec, model_path) = match model_spec {
        Some(spec) => resolve_model_path(&mod_reg, &spec)?,
        None => {
            let first = mod_reg.list()?.into_iter().next().ok_or_else(|| {
                anyhow::anyhow!(
                    "No local model configured or registered.\nWhy: providers.local.model is unset and kodai.db has no pulled models.\nTry: run `kodai models pull <hf_repo>[:quant]` or pass `--model <path-to.gguf>`."
                )
            })?;
            let p = first.path.clone();
            (Some(first), p)
        }
    };
    if let Some(rec) = &model_rec {
        let _ = mod_reg.touch(&rec.id);
    }

    let mgr = EngineManager::new(&paths.data, &paths.cache);
    let config_preferred_backend = match &cfg.engine.backend_preference {
        BackendPreference::Auto => None,
        BackendPreference::List(list) => list.iter().find_map(|s| BackendKind::from_str(s).ok()),
    };
    let preferred_backend = config_preferred_backend.or_else(|| {
        BackendProfile::load(&paths.data)
            .ok()
            .flatten()
            .and_then(|p| p.ranked.first().map(|r| r.backend))
    });
    let resolved = mgr.resolve_engine(preferred_backend, true)?;

    let hw = probe_hardware(Some(&resolved.binary));
    let meta: Option<GgufMetadata> = parse_gguf_file(&model_path).ok();
    let vram_free = hw
        .devices
        .iter()
        .filter(|d| !d.is_software)
        .filter_map(|d| d.vram_free_mb.or(d.vram_total_mb))
        .max();
    let rec = meta
        .as_ref()
        .map(|m| recommend(hw.ram_total_mb, hw.ram_available_mb, vram_free, m));

    let chosen_backend = match config_preferred_backend {
        Some(pref) if pref == resolved.backend => pref,
        _ => recommend_backend(&hw.devices, &[resolved.backend], std::env::consts::OS),
    };
    let mut sup_cfg = SupervisorConfig::new(resolved.binary, chosen_backend, model_path.clone());
    sup_cfg.key_dir = Some(paths.runtime.join("engine-keys"));
    let ctx_size = match cfg.engine.context_size {
        AutoOrU64::Fixed(n) => u32::try_from(n)
            .map_err(|_| anyhow::anyhow!("engine.context_size ({n}) exceeds u32::MAX"))?,
        AutoOrU64::Auto => rec.as_ref().map(|r| r.ctx_size).unwrap_or(4096),
    };
    let gpu_layers = match cfg.engine.gpu_layers {
        AutoOrU64::Fixed(n) => Some(
            u32::try_from(n)
                .map_err(|_| anyhow::anyhow!("engine.gpu_layers ({n}) exceeds u32::MAX"))?,
        ),
        AutoOrU64::Auto => {
            if chosen_backend == BackendKind::Cpu {
                Some(0)
            } else {
                rec.as_ref().map(|r| r.ngl)
            }
        }
    };
    let kv_type = if cfg.engine.kv_cache_type.eq_ignore_ascii_case("auto") {
        rec.as_ref()
            .map(|r| r.kv_cache_type.clone())
            .unwrap_or_else(|| "q8_0".to_string())
    } else {
        cfg.engine.kv_cache_type.clone()
    };

    let slot_save_path = if cfg.engine.snapshot_prefix_cache {
        let dir = mgr.kv_cache_dir();
        let _ = std::fs::create_dir_all(&dir);
        let max_bytes = cfg.engine.kv_cache_disk_mb.saturating_mul(1024 * 1024);
        let kv_store = KvCacheStore::new(dir.clone(), max_bytes);
        if let Err(err) = kv_store.enforce_budget() {
            eprintln!("warn: KV cache budget/orphan pruning skipped ({err})");
        }
        Some(dir)
    } else {
        None
    };
    let _idle_unloader = IdleUnloader::new(cfg.engine.idle_unload_minutes);

    sup_cfg.params = EngineParams {
        ctx_size: Some(ctx_size),
        gpu_layers,
        kv_cache_type: Some(kv_type),
        device: if chosen_backend == BackendKind::Cpu {
            Some("none".to_string())
        } else {
            None
        },
        slot_save_path,
        ..sup_cfg.params
    };

    let mut supervisor = EngineSupervisor::start(sup_cfg).await?;
    let engine_pid = supervisor.pid();
    let provider_res = LocalEngineProvider::new(LocalEngineConfig::new(
        supervisor.base_url(),
        supervisor.api_key().to_string(),
        model_path.display().to_string(),
        ctx_size as usize,
    ));
    let provider = match provider_res {
        Ok(p) => p,
        Err(e) => {
            supervisor.shutdown();
            return Err(e.into());
        }
    };

    let tools = ToolRegistry::with_builtins();
    let sessions = SessionStore::new(&paths.data);
    let audit_dir = paths.state.join("audit");
    let audit_log = match AuditLog::open(&audit_dir) {
        Ok(log) => log,
        Err(err) => {
            supervisor.shutdown();
            bail!(
                "Could not open audit log at '{}'.\nWhy: {err}\nTry: run `kodai audit verify` or check directory permissions.",
                audit_dir.display()
            );
        }
    };
    let ram_mb = match cfg.budget.ram_mb {
        AutoOrU64::Auto => None,
        AutoOrU64::Fixed(mb) => Some(mb),
    };
    let agent = AgentLoop::new(&provider, &tools, approval, Some(&sessions))
        .with_budget(crate::budget_from_config(cfg, max_steps_override))
        .with_ram_budget_mb(ram_mb)
        .with_local_only(cfg.general.local_only)
        .with_allow_cloud_fallback(cfg.routing.allow_cloud_fallback)
        .with_engine_pid(Some(engine_pid))
        .with_audit_log(&audit_log);

    let run_res = agent
        .run(
            &AgentConfig {
                workspace: workspace.to_path_buf(),
                mode: mode_override.unwrap_or(cfg.general.mode),
                max_steps: max_steps_override.unwrap_or(cfg.budget.max_steps),
                cancellation,
            },
            task,
            prior_messages,
        )
        .await;

    supervisor.shutdown();

    let outcome = run_res?;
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

    Ok((if outcome.finished { 0 } else { 4 }, outcome.steps))
}

fn resolve_model_path(
    reg: &ModelRegistry,
    id_or_path: &str,
) -> Result<(Option<ModelRecord>, PathBuf)> {
    if let Some(rec) = reg.get(id_or_path)? {
        if rec.path.exists() {
            return Ok((Some(rec.clone()), rec.path));
        }
    }
    let p = PathBuf::from(id_or_path);
    if p.exists() {
        return Ok((None, p));
    }
    Err(kodai_models::ModelError::NotFound {
        id: id_or_path.to_string(),
    }
    .into())
}
