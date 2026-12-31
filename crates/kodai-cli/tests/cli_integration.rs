//! Integration tests for `kodai` CLI.

use std::process::Command;

use tempfile::TempDir;

fn kodai_bin() -> &'static str {
    env!("CARGO_BIN_EXE_kodai")
}

#[test]
fn version_flag_prints_version_and_target() {
    let out = Command::new(kodai_bin())
        .arg("--version")
        .output()
        .expect("run kodai --version");
    assert!(out.status.success(), "exit status: {:?}", out.status);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("kodai "), "stdout: {stdout}");
    assert!(stdout.contains("target "), "stdout: {stdout}");
}

#[test]
fn doctor_json_contains_expected_probes() {
    let tmp = TempDir::new().expect("tempdir");
    let out = Command::new(kodai_bin())
        .args(["--portable", "doctor", "--json"])
        .env("KODAI_CONFIG_DIR", tmp.path().join("cfg"))
        .env("KODAI_DATA_DIR", tmp.path().join("dat"))
        .env("KODAI_CACHE_DIR", tmp.path().join("cac"))
        .env("KODAI_STATE_DIR", tmp.path().join("sta"))
        .env("KODAI_RUNTIME_DIR", tmp.path().join("run"))
        .output()
        .expect("run kodai doctor --json");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid doctor json");
    let probes = parsed["probes"].as_array().expect("probes array");
    let names: Vec<&str> = probes.iter().filter_map(|p| p["name"].as_str()).collect();
    for expected in [
        "os_arch",
        "shell",
        "git",
        "ram",
        "cpu",
        "engine",
        "gpu",
        "index",
        "ram_governor",
        "config",
        "dirs",
    ] {
        assert!(names.contains(&expected), "missing probe: {expected}");
    }
}

#[test]
fn doctor_gpu_engine_and_models_cli_json_commands() {
    let tmp = TempDir::new().expect("tempdir");
    let envs = [
        ("KODAI_CONFIG_DIR", tmp.path().join("cfg")),
        ("KODAI_DATA_DIR", tmp.path().join("dat")),
        ("KODAI_CACHE_DIR", tmp.path().join("cac")),
        ("KODAI_STATE_DIR", tmp.path().join("sta")),
        ("KODAI_RUNTIME_DIR", tmp.path().join("run")),
    ];

    let mut doc_cmd = Command::new(kodai_bin());
    doc_cmd.args(["doctor", "--gpu", "--json"]);
    for (k, v) in &envs {
        doc_cmd.env(k, v);
    }
    let doc_out = doc_cmd.output().expect("doctor --gpu --json");
    assert!(
        doc_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&doc_out.stderr)
    );
    let doc_json: serde_json::Value =
        serde_json::from_slice(&doc_out.stdout).expect("doctor gpu json");
    assert!(doc_json["gpu"]["recommended_backend"].is_string());

    let mut eng_cmd = Command::new(kodai_bin());
    eng_cmd.args(["engine", "list", "--json"]);
    for (k, v) in &envs {
        eng_cmd.env(k, v);
    }
    let eng_out = eng_cmd.output().expect("engine list");
    assert!(eng_out.status.success());
    let eng_json: serde_json::Value = serde_json::from_slice(&eng_out.stdout).expect("engine json");
    assert_eq!(eng_json["pinned_version"], "b12110");

    let gguf_path = tmp.path().join("tiny.gguf");
    let gguf_bytes =
        kodai_models::build_synthetic_gguf_v3("qwen2", "tiny", 15, 8192, 16, 16, 4, 2048, None);
    std::fs::write(&gguf_path, gguf_bytes).expect("write gguf");

    let mut rec_cmd = Command::new(kodai_bin());
    rec_cmd.args([
        "models",
        "recommend",
        gguf_path.to_str().expect("utf8 path"),
        "--json",
    ]);
    for (k, v) in &envs {
        rec_cmd.env(k, v);
    }
    let rec_out = rec_cmd.output().expect("models recommend");
    assert!(
        rec_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&rec_out.stderr)
    );
    let rec_json: serde_json::Value =
        serde_json::from_slice(&rec_out.stdout).expect("recommend json");
    assert!(rec_json["ctx_size"].as_u64().unwrap_or(0) >= 2048);
}

#[test]
fn config_validate_succeeds_with_defaults() {
    let tmp = TempDir::new().expect("tempdir");
    let out = Command::new(kodai_bin())
        .args(["config", "validate"])
        .env("KODAI_CONFIG_DIR", tmp.path().join("cfg"))
        .env("KODAI_STATE_DIR", tmp.path().join("sta"))
        .output()
        .expect("run kodai config validate");
    assert!(out.status.success());
}
