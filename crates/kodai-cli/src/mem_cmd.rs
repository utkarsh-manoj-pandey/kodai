//! Cross-platform memory and binary-size regression harness (`kodai eval mem`, M05 §8).

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use kodai_core::{AgentConfig, AgentLoop, AutoApproveHandler, Mode};
use kodai_index::{index_workspace, IndexController, IndexStore, IndexerConfig};
use kodai_testutil::{MockProvider, MockTurn};
use kodai_tools::ToolRegistry;
use serde::Serialize;
use sysinfo::{Pid, ProcessesToUpdate, System};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

/// Machine-readable result emitted by `kodai eval mem`.
#[derive(Debug, Clone, Serialize)]
pub struct MemRegressionReport {
    /// Synthetic repo file count generated.
    pub files: usize,
    /// Idle RSS before indexing/agent run (MiB).
    pub idle_rss_mb: f64,
    /// Peak RSS observed across indexing and mock agent loop (MiB).
    pub peak_rss_mb: f64,
    /// Current executable binary size (MiB).
    pub binary_mb: f64,
    /// Configured idle RSS limit (MiB).
    pub idle_limit_mb: f64,
    /// Configured active RSS limit (MiB).
    pub active_limit_mb: f64,
    /// Configured binary size limit (MiB).
    pub bin_limit_mb: f64,
    /// Elapsed wall time in milliseconds.
    pub wall_ms: u64,
    /// True when all limits passed.
    pub passed: bool,
}

/// Generate a synthetic repository, sample RSS before/during indexing + mock agent run,
/// check against `idle_limit_mb`, `active_limit_mb`, and `bin_limit_mb`, and print JSON.
pub async fn run_mem_regression(
    files: usize,
    idle_limit_mb: f64,
    active_limit_mb: f64,
    bin_limit_mb: f64,
    out_file: Option<&Path>,
) -> Result<i32> {
    let mut sys = System::new();
    let pid = Pid::from_u32(std::process::id());
    let idle_bytes = sample_rss(&mut sys, pid);
    let peak_tracker = Arc::new(AtomicU64::new(idle_bytes));
    let stop_sampler = Arc::new(AtomicBool::new(false));
    let sampler_peak = Arc::clone(&peak_tracker);
    let sampler_stop = Arc::clone(&stop_sampler);
    // Continuous 100 ms RSS sampler thread matching M05 §8 regression gate spec.
    let sampler_handle = std::thread::spawn(move || {
        let mut s = System::new();
        while !sampler_stop.load(Ordering::Acquire) {
            let rss = sample_rss(&mut s, pid);
            sampler_peak.fetch_max(rss, Ordering::AcqRel);
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    let start = Instant::now();

    let tmp = TempDir::new()?;
    let count = files.max(10);
    for i in 0..count {
        let shard = tmp.path().join(format!("pkg_{:02}", i % 64));
        if i < 64 {
            fs::create_dir_all(&shard)?;
        }
        fs::write(
            shard.join(format!("f_{i}.rs")),
            format!("pub fn f_{i}(x: i32) -> i32 {{ x + {i} }}\n"),
        )?;
    }
    peak_tracker.fetch_max(sample_rss(&mut sys, pid), Ordering::AcqRel);
    eprintln!(
        "[mem] generated {count} files in {} ms",
        start.elapsed().as_millis()
    );

    let mut store = IndexStore::open_workspace(tmp.path())?;
    let idx_t0 = Instant::now();
    let _ = index_workspace(
        tmp.path(),
        &mut store,
        &IndexerConfig::default(),
        &IndexController::new(),
    )?;
    peak_tracker.fetch_max(sample_rss(&mut sys, pid), Ordering::AcqRel);
    eprintln!(
        "[mem] indexed {count} files in {} ms (peak_rss={:.2} MiB)",
        idx_t0.elapsed().as_millis(),
        peak_tracker.load(Ordering::Acquire) as f64 / (1024.0 * 1024.0)
    );

    let mock = MockProvider::new(vec![
        MockTurn::tool_call("c1", "search_symbols", r#"{"query":"f_1","fuzzy":false}"#),
        MockTurn::tool_call("c2", "finish", r#"{"summary":"mem regression ok"}"#),
    ]);
    let tools = ToolRegistry::with_builtins();
    let approval = AutoApproveHandler;
    let agent = AgentLoop::new(&mock, &tools, &approval, None);
    let _ = agent
        .run(
            &AgentConfig {
                workspace: tmp.path().to_path_buf(),
                mode: Mode::Ask,
                max_steps: 5,
                cancellation: CancellationToken::new(),
            },
            "Verify memory budget",
            None,
        )
        .await?;
    stop_sampler.store(true, Ordering::Release);
    let _ = sampler_handle.join();
    peak_tracker.fetch_max(sample_rss(&mut sys, pid), Ordering::AcqRel);
    let peak_bytes = peak_tracker.load(Ordering::Acquire);

    let binary_bytes = std::env::current_exe()
        .ok()
        .and_then(|p| fs::metadata(p).ok())
        .map(|m| m.len())
        .unwrap_or(0);

    let idle_rss_mb = idle_bytes as f64 / (1024.0 * 1024.0);
    let peak_rss_mb = peak_bytes as f64 / (1024.0 * 1024.0);
    let binary_mb = binary_bytes as f64 / (1024.0 * 1024.0);
    let passed =
        idle_rss_mb <= idle_limit_mb && peak_rss_mb <= active_limit_mb && binary_mb <= bin_limit_mb;

    let report = MemRegressionReport {
        files: count,
        idle_rss_mb: (idle_rss_mb * 100.0).round() / 100.0,
        peak_rss_mb: (peak_rss_mb * 100.0).round() / 100.0,
        binary_mb: (binary_mb * 100.0).round() / 100.0,
        idle_limit_mb,
        active_limit_mb,
        bin_limit_mb,
        wall_ms: start.elapsed().as_millis() as u64,
        passed,
    };
    let json = serde_json::to_string_pretty(&report)?;
    if let Some(p) = out_file {
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(p, &json)?;
    }
    println!("{json}");
    Ok(if passed { 0 } else { 1 })
}

fn sample_rss(sys: &mut System, pid: Pid) -> u64 {
    sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    sys.process(pid).map(|p| p.memory()).unwrap_or(0)
}
