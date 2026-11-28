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
    for expected in ["os_arch", "shell", "git", "ram", "cpu", "config", "dirs"] {
        assert!(names.contains(&expected), "missing probe: {expected}");
    }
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
