//! Handlers for `kodai index`, `kodai map`, and `kodai eval run --suite mini`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use kodai_context::{Focus, RepoMap};
use kodai_core::{AgentConfig, AgentLoop, AutoApproveHandler, Config, Mode};
use kodai_index::{index_workspace, IndexController, IndexStore, IndexerConfig};
use kodai_providers::LlmProvider;
use kodai_testutil::{MockProvider, MockTurn};
use kodai_tools::ToolRegistry;
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessesToUpdate, System};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

/// Metadata for a single KodaiBench-mini task (`evals/kodaibench-mini/<id>/task.json`).
#[derive(Debug, Clone, Deserialize)]
pub struct EvalTaskMeta {
    /// Task identifier (`T01`..`T10`).
    pub id: String,
    /// Programming language (`python`, `rust`, `typescript`, `javascript`, `go`).
    pub lang: String,
    /// Short task title.
    pub title: String,
    /// Natural-language task prompt handed to the agent.
    pub goal: String,
    /// Command argv executed in the temp fixture repo copy to score pass/fail (`0` = pass).
    pub check_argv: Vec<String>,
}

/// Result row for a single eval task.
#[derive(Debug, Clone, Serialize)]
pub struct EvalTaskResult {
    /// Task ID.
    pub id: String,
    /// Language.
    pub lang: String,
    /// Title.
    pub title: String,
    /// Whether the automatic check script exited 0.
    pub passed: bool,
    /// Whether the agent loop completed without error/crash.
    pub agent_ok: bool,
    /// Agent steps executed.
    pub steps: u32,
    /// Wall time in milliseconds (agent + check).
    pub wall_ms: u64,
    /// Peak RSS observed (MiB) for the Kodai process.
    pub peak_rss_mb: u64,
    /// Short error or check summary.
    pub detail: String,
}

/// Aggregate benchmark report serialized as `results.json` and `results.md`.
#[derive(Debug, Clone, Serialize)]
pub struct EvalSuiteReport {
    /// Suite name (`mini`).
    pub suite: String,
    /// Model/profile label (`mock`, `local`, provider name).
    pub model: String,
    /// Total tasks run.
    pub total: usize,
    /// Passed count.
    pub passed: usize,
    /// Pass rate (`0.0..=1.0`).
    pub pass_rate: f64,
    /// Total wall time in milliseconds.
    pub total_wall_ms: u64,
    /// Peak process RSS in MiB.
    pub peak_rss_mb: u64,
    /// Per-task outcomes.
    pub tasks: Vec<EvalTaskResult>,
}

/// Run `kodai index build|stats`.
pub fn run_index_build(workspace: &Path, json_out: bool) -> Result<i32> {
    let mut store = IndexStore::open_workspace(workspace)?;
    let report = index_workspace(
        workspace,
        &mut store,
        &IndexerConfig::default(),
        &IndexController::new(),
    )?;
    let stats = store.stats()?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "report": report,
                "stats": stats,
            }))?
        );
    } else {
        println!(
            "Indexed {} file(s) ({} updated, {} unchanged, {} skipped, {} removed). Symbols: {}, imports: {}, db: {} bytes.",
            report.files_seen,
            report.files_updated,
            report.files_unchanged,
            report.files_skipped,
            report.files_removed,
            stats.symbols,
            stats.imports,
            stats.db_bytes
        );
    }
    Ok(0)
}

/// Run `kodai map`.
pub fn run_map(workspace: &Path, budget_tokens: usize, goal: &str) -> Result<i32> {
    let mut store = IndexStore::open_workspace(workspace)?;
    if store.stats()?.files == 0 {
        let _ = index_workspace(
            workspace,
            &mut store,
            &IndexerConfig::default(),
            &IndexController::new(),
        )?;
    }
    let focus = Focus {
        goal: goal.to_string(),
        touched_files: Vec::new(),
        focus_files: Vec::new(),
    };
    let rendered = RepoMap::render(&store, budget_tokens, &focus)?;
    println!("{rendered}");
    Ok(0)
}

/// Run `kodai eval run --suite <suite> --model <profile>`.
pub async fn run_eval(
    workspace: &Path,
    cfg: &Config,
    suite: &str,
    model_profile: &str,
    out_dir: Option<&Path>,
    max_steps: u32,
) -> Result<i32> {
    if suite != "mini" {
        bail!("Unsupported eval suite '{suite}'. Supported suites: mini");
    }
    let suite_dir = workspace.join("evals").join("kodaibench-mini");
    if !suite_dir.is_dir() {
        bail!(
            "Could not find eval suite directory '{}'.\nTry: pass `--workspace <repo-root>` where `evals/kodaibench-mini/` resides.",
            suite_dir.display()
        );
    }

    let mut task_dirs: Vec<PathBuf> = std::fs::read_dir(&suite_dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.join("task.json").exists())
        .collect();
    task_dirs.sort();
    if task_dirs.is_empty() {
        bail!("No task fixtures found under '{}'.", suite_dir.display());
    }

    let mut sys = System::new();
    let pid = Pid::from_u32(std::process::id());
    let mut peak_rss_bytes = sample_rss(&mut sys, pid);
    let suite_start = Instant::now();
    let mut results = Vec::new();
    let tools = ToolRegistry::with_builtins();

    for tdir in task_dirs {
        let meta_raw = std::fs::read_to_string(tdir.join("task.json"))
            .with_context(|| format!("reading {}/task.json", tdir.display()))?;
        let meta: EvalTaskMeta = serde_json::from_str(&meta_raw)
            .with_context(|| format!("parsing {}/task.json", tdir.display()))?;

        let tmp = TempDir::new()?;
        copy_dir_recursive(&tdir.join("repo"), tmp.path())?;
        if tdir.join("check.py").exists() {
            std::fs::copy(tdir.join("check.py"), tmp.path().join("check.py"))?;
        }

        let task_start = Instant::now();
        let (agent_ok, steps, agent_note) = if model_profile == "mock" {
            let mock = MockProvider::new(vec![
                MockTurn::tool_call("c1", "list_dir", r#"{"path":"."}"#),
                MockTurn::tool_call("c2", "finish", r#"{"summary":"mock harness dry-run"}"#),
            ]);
            run_eval_agent(&mock, &tools, tmp.path(), &meta.goal, max_steps).await
        } else if model_profile == "local" && cfg.engine.mode == "managed" {
            let paths = kodai_core::Paths::discover(&kodai_core::PathOpts {
                workspace: Some(workspace.to_path_buf()),
                portable: cfg.general.portable,
                portable_root: None,
                env_overrides: kodai_core::PathEnvOverrides::from_env(),
            })?;
            let approval = AutoApproveHandler;
            match crate::local_cmds::run_local_engine_task_with_steps(
                &paths,
                tmp.path(),
                cfg,
                &meta.goal,
                None,
                Some(max_steps),
                Some(Mode::Ask),
                &approval,
                false,
                None,
                CancellationToken::new(),
            )
            .await
            {
                Ok((code, actual_steps)) => (
                    code == 0,
                    actual_steps,
                    format!("local managed exit={code}"),
                ),
                Err(err) => (false, 0, format!("local managed error: {err}")),
            }
        } else {
            let provider = crate::build_provider(cfg, Some(model_profile), None)?;
            run_eval_agent(&provider, &tools, tmp.path(), &meta.goal, max_steps).await
        };

        let rss_now = sample_rss(&mut sys, pid);
        if rss_now > peak_rss_bytes {
            peak_rss_bytes = rss_now;
        }

        let (passed, check_note) = run_check_script(tmp.path(), &meta.check_argv);
        results.push(EvalTaskResult {
            id: meta.id,
            lang: meta.lang,
            title: meta.title,
            passed,
            agent_ok,
            steps,
            wall_ms: task_start.elapsed().as_millis() as u64,
            peak_rss_mb: rss_now / (1024 * 1024),
            detail: if passed {
                "PASS".to_string()
            } else {
                format!("{agent_note}; {check_note}")
            },
        });
    }

    let passed = results.iter().filter(|r| r.passed).count();
    let total = results.len();
    let report = EvalSuiteReport {
        suite: suite.to_string(),
        model: model_profile.to_string(),
        total,
        passed,
        pass_rate: if total == 0 {
            0.0
        } else {
            passed as f64 / total as f64
        },
        total_wall_ms: suite_start.elapsed().as_millis() as u64,
        peak_rss_mb: peak_rss_bytes / (1024 * 1024),
        tasks: results,
    };

    let md = format_markdown_report(&report);
    if let Some(dir) = out_dir {
        std::fs::create_dir_all(dir)?;
        std::fs::write(
            dir.join("results.json"),
            serde_json::to_string_pretty(&report)?,
        )?;
        std::fs::write(dir.join("results.md"), &md)?;
    }
    println!("{md}");
    Ok(0)
}

async fn run_eval_agent(
    provider: &dyn LlmProvider,
    tools: &ToolRegistry,
    ws: &Path,
    goal: &str,
    max_steps: u32,
) -> (bool, u32, String) {
    let approval = AutoApproveHandler;
    let agent = AgentLoop::new(provider, tools, &approval, None);
    match agent
        .run(
            &AgentConfig {
                workspace: ws.to_path_buf(),
                mode: Mode::Ask,
                max_steps,
                cancellation: CancellationToken::new(),
            },
            goal,
            None,
        )
        .await
    {
        Ok(out) => (out.finished, out.steps, out.summary),
        Err(err) => (false, 0, format!("agent error: {err}")),
    }
}

fn run_check_script(cwd: &Path, argv: &[String]) -> (bool, String) {
    use std::io::Read;
    let Some((prog, args)) = argv.split_first() else {
        return (false, "empty check_argv".to_string());
    };
    let mut child = match Command::new(prog)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(err) => return (false, format!("failed to run check '{prog}': {err}")),
    };
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(r) = pipe {
                let _ = r.take(64 * 1024).read_to_end(&mut buf);
            }
            buf
        })
    };
    let out_h = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let err_h = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_h.join();
                let _ = err_h.join();
                return (false, format!("check '{prog}' timed out after 60s"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_h.join();
                let _ = err_h.join();
                return (false, format!("failed waiting for check '{prog}': {err}"));
            }
        }
    };
    let stdout_bytes = out_h.join().unwrap_or_default();
    let stderr_bytes = err_h.join().unwrap_or_default();
    if status.success() {
        (true, "check passed".to_string())
    } else {
        let err = String::from_utf8_lossy(&stderr_bytes);
        let stdout = String::from_utf8_lossy(&stdout_bytes);
        let msg = format!("{stdout} {err}")
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("check failed")
            .trim()
            .chars()
            .take(160)
            .collect::<String>();
        (false, msg)
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            std::fs::create_dir_all(&target)?;
            copy_dir_recursive(&entry.path(), &target)?;
        } else if ty.is_file() {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn sample_rss(sys: &mut System, pid: Pid) -> u64 {
    sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    sys.process(pid).map(|p| p.memory()).unwrap_or(0)
}

fn format_markdown_report(report: &EvalSuiteReport) -> String {
    let mut out = format!(
        "# KodaiBench-{} Results (`{}`)\n\n\
         - **Passed:** {}/{} ({:.1}%)\n\
         - **Total wall time:** {} ms\n\
         - **Peak RSS:** {} MiB\n\n\
         | ID | Lang | Title | Pass | Agent OK | Steps | Wall (ms) | RSS (MiB) | Detail |\n\
         |---|---|---|---|---|---|---|---|---|\n",
        report.suite,
        report.model,
        report.passed,
        report.total,
        report.pass_rate * 100.0,
        report.total_wall_ms,
        report.peak_rss_mb
    );
    for t in &report.tasks {
        let clean_detail = t.detail.replace('|', "/").replace('\n', " ");
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            t.id,
            t.lang,
            t.title,
            if t.passed { "yes" } else { "no" },
            if t.agent_ok { "yes" } else { "no" },
            t.steps,
            t.wall_ms,
            t.peak_rss_mb,
            clean_detail
        ));
    }
    out
}
