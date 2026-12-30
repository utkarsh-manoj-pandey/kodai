//! Hardware detection, `--list-devices` parsing, and GPU Doctor diagnostics.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use kodai_sandbox::spawn_in_process_tree;

use serde::{Deserialize, Serialize};
use sysinfo::System;

use crate::manifest::{backend_impl, BackendKind};

/// GPU Doctor signature rules embedded from `rules/gpu_doctor.toml`.
pub const EMBEDDED_GPU_DOCTOR_TOML: &str = include_str!("../../../rules/gpu_doctor.toml");

/// Detected inference device returned by `<engine> --list-devices`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// Backend managing this device.
    pub backend: BackendKind,
    /// Device name / identifier.
    pub name: String,
    /// Optional device index reported by engine.
    pub index: Option<usize>,
    /// Total VRAM in MiB (if reported).
    pub vram_total_mb: Option<u64>,
    /// Free VRAM in MiB (if reported).
    pub vram_free_mb: Option<u64>,
    /// Optional driver string.
    pub driver: Option<String>,
    /// Whether this device is a software renderer (`llvmpipe`, `lavapipe`, `SwiftShader`, etc.).
    pub is_software: bool,
}

/// Optional diagnostic CLI probe output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticToolResult {
    /// Tool name (`nvidia-smi`, `rocm-smi`, `vulkaninfo`, `sycl-ls`).
    pub tool: String,
    /// Whether the tool executed successfully.
    pub available: bool,
    /// Trimmed first-line / short summary.
    pub summary: String,
}

/// Full hardware snapshot for `kodai doctor --gpu` and the model recommender.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareReport {
    /// OS identifier.
    pub os: String,
    /// CPU architecture.
    pub arch: String,
    /// Total physical system RAM in MiB.
    pub ram_total_mb: u64,
    /// Currently available system RAM in MiB.
    pub ram_available_mb: u64,
    /// Logical CPU core count.
    pub cpu_cores: usize,
    /// CPU brand string.
    pub cpu_brand: String,
    /// Devices reported by `<engine> --list-devices`.
    pub devices: Vec<DeviceInfo>,
    /// Optional vendor CLI probe results (diagnostic only).
    pub tool_probes: Vec<DiagnosticToolResult>,
    /// Diagnostics triggered by `rules/gpu_doctor.toml`.
    pub diagnostics: Vec<GpuDiagnostic>,
}

/// Matched GPU doctor rule + OS-aware remediation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuDiagnostic {
    /// Rule identifier.
    pub id: String,
    /// Likely cause.
    pub cause: String,
    /// Actionable fix message for the current OS.
    pub fix: String,
}

#[derive(Debug, Deserialize)]
struct GpuDoctorFile {
    rule: Vec<GpuDoctorRule>,
}

#[derive(Debug, Deserialize)]
struct GpuDoctorRule {
    id: String,
    signatures: Vec<String>,
    cause: String,
    linux_fix: Option<String>,
    windows_fix: Option<String>,
    macos_fix: Option<String>,
    default_fix: String,
}

impl GpuDoctorRule {
    fn fix_for_os(&self, os: &str) -> String {
        match os {
            "linux" => self.linux_fix.as_deref(),
            "windows" => self.windows_fix.as_deref(),
            "macos" => self.macos_fix.as_deref(),
            _ => None,
        }
        .unwrap_or(&self.default_fix)
        .to_string()
    }
}

/// Return `true` when `device_name` identifies a CPU-emulated software renderer.
///
/// Per `docs/GPU_BACKEND_MATRIX.md`, software renderers must never be ranked above CPU.
#[must_use]
pub fn is_software_renderer(device_name: &str) -> bool {
    let lower = device_name.to_ascii_lowercase();
    lower.contains("llvmpipe")
        || lower.contains("lavapipe")
        || lower.contains("swiftshader")
        || lower.contains("microsoft basic render")
}

/// Parse `<engine> --list-devices` output into structured [`DeviceInfo`] entries.
#[must_use]
pub fn parse_list_devices(output: &str) -> Vec<DeviceInfo> {
    let mut devices = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("available devices:")
            || trimmed.eq_ignore_ascii_case("(none)")
        {
            continue;
        }
        // Format examples:
        //   `Vulkan0: Intel(R) Arc(tm) A770 Graphics (16384 MiB, 15900 MiB free)`
        //   `CUDA0: NVIDIA GeForce RTX 4090 (24564 MiB, 23800 MiB free)`
        //   `Metal: Apple M2 Pro (16384 MiB, 16384 MiB free)`
        let Some((prefix, rest)) = trimmed.split_once(':') else {
            continue;
        };
        let prefix_trim = prefix.trim();
        let lower_prefix = prefix_trim.to_ascii_lowercase();
        let (backend, digits_str) = if let Some(s) = lower_prefix.strip_prefix("vulkan") {
            (BackendKind::Vulkan, s)
        } else if let Some(s) = lower_prefix.strip_prefix("cuda") {
            (BackendKind::Cuda, s)
        } else if let Some(s) = lower_prefix.strip_prefix("rocm") {
            (BackendKind::Hip, s)
        } else if let Some(s) = lower_prefix.strip_prefix("hip") {
            (BackendKind::Hip, s)
        } else if let Some(s) = lower_prefix.strip_prefix("metal") {
            (BackendKind::Metal, s)
        } else if let Some(s) = lower_prefix.strip_prefix("sycl") {
            (BackendKind::Sycl, s)
        } else if let Some(s) = lower_prefix.strip_prefix("cpu") {
            (BackendKind::Cpu, s)
        } else {
            continue;
        };
        let index = digits_str.trim().parse::<usize>().ok();
        let rest_trim = rest.trim();
        let (name, vram_total_mb, vram_free_mb) = parse_device_name_and_vram(rest_trim);
        let is_software = is_software_renderer(&name);
        devices.push(DeviceInfo {
            backend,
            name,
            index,
            vram_total_mb,
            vram_free_mb,
            driver: None,
            is_software,
        });
    }
    devices
}

fn parse_device_name_and_vram(raw: &str) -> (String, Option<u64>, Option<u64>) {
    if let Some(open_idx) = raw.rfind('(') {
        if raw.ends_with(')') {
            let name = raw[..open_idx].trim().to_string();
            let inside = &raw[open_idx + 1..raw.len() - 1];
            let mut total = None;
            let mut free = None;
            for part in inside.split(',') {
                let p = part.trim().to_ascii_lowercase();
                if let Some(num) = extract_mib(&p) {
                    if p.contains("free") {
                        free = Some(num);
                    } else if total.is_none() {
                        total = Some(num);
                    }
                }
            }
            if total.is_some() || free.is_some() {
                return (name, total, free);
            }
        }
    }
    (raw.to_string(), None, None)
}

fn extract_mib(s: &str) -> Option<u64> {
    let mut digits = String::new();
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else if !digits.is_empty() {
            break;
        }
    }
    let val: u64 = digits.parse().ok()?;
    if s.contains("gib") || s.contains("gb") {
        Some(val.saturating_mul(1024))
    } else {
        Some(val)
    }
}

/// Match `text` (engine stderr, `--list-devices` output, or probe text) against `rules/gpu_doctor.toml`.
#[must_use]
pub fn diagnose_output(text: &str, os: &str) -> Vec<GpuDiagnostic> {
    let Ok(parsed) = toml::from_str::<GpuDoctorFile>(EMBEDDED_GPU_DOCTOR_TOML) else {
        return Vec::new();
    };
    let lower = text.to_ascii_lowercase();
    let mut out = Vec::new();
    for rule in parsed.rule {
        if rule
            .signatures
            .iter()
            .any(|sig| lower.contains(&sig.to_ascii_lowercase()))
        {
            out.push(GpuDiagnostic {
                id: rule.id.clone(),
                cause: rule.cause.clone(),
                fix: rule.fix_for_os(os),
            });
        }
    }
    out
}

/// Probe system hardware, optional engine `--list-devices`, and optional vendor CLI tools.
#[must_use]
pub fn probe_hardware(engine_bin: Option<&Path>) -> HardwareReport {
    let mut sys = System::new();
    sys.refresh_memory();
    sys.refresh_cpu_all();
    let ram_total_mb = sys.total_memory() / (1024 * 1024);
    let ram_available_mb = sys.available_memory() / (1024 * 1024);
    let cpu_cores = sys.cpus().len();
    let cpu_brand = sys
        .cpus()
        .first()
        .map(|c| c.brand().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| std::env::consts::ARCH.to_string());

    let mut raw_text = String::new();
    let devices = if let Some(bin) = engine_bin {
        match Command::new(bin).arg("--list-devices").output() {
            Ok(out) => {
                let text = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                raw_text.push_str(&text);
                parse_list_devices(&text)
            }
            Err(_) => Vec::new(),
        }
    } else {
        Vec::new()
    };

    let diagnostic_cmds: &[(&str, &[&str])] = &[
        (
            "nvidia-smi",
            &[
                "--query-gpu=name,memory.total,driver_version",
                "--format=csv,noheader",
            ],
        ),
        ("rocm-smi", &["--showproductname"]),
        ("vulkaninfo", &["--summary"]),
        ("sycl-ls", &[]),
    ];

    let mut tool_probes = Vec::new();
    for (bin, args) in diagnostic_cmds {
        if let Some((ok, combined)) = run_probe_cmd_timeout(bin, args, Duration::from_secs(5)) {
            if !ok {
                raw_text.push('\n');
                raw_text.push_str(&combined);
            }
            let first = combined
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("ok")
                .chars()
                .take(120)
                .collect();
            tool_probes.push(DiagnosticToolResult {
                tool: (*bin).to_string(),
                available: ok,
                summary: first,
            });
        }
    }

    for d in &devices {
        if d.is_software {
            raw_text.push('\n');
            raw_text.push_str(&d.name);
        }
    }

    let diagnostics = diagnose_output(&raw_text, std::env::consts::OS);

    HardwareReport {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        ram_total_mb,
        ram_available_mb,
        cpu_cores,
        cpu_brand,
        devices,
        tool_probes,
        diagnostics,
    }
}

/// Recommend the best supported backend for this machine per `docs/GPU_BACKEND_MATRIX.md`.
#[must_use]
pub fn recommend_backend(
    devices: &[DeviceInfo],
    installed: &[BackendKind],
    os: &str,
) -> BackendKind {
    let is_usable = |b: BackendKind| {
        backend_impl(b).capability(os).is_supported()
            && (installed.is_empty() || installed.contains(&b))
    };

    // On macOS, prefer Metal when supported and visible/installed.
    if os == "macos"
        && is_usable(BackendKind::Metal)
        && devices
            .iter()
            .any(|d| d.backend == BackendKind::Metal && !d.is_software)
    {
        return BackendKind::Metal;
    }

    // Prefer non-software Vulkan device when supported.
    if is_usable(BackendKind::Vulkan)
        && devices
            .iter()
            .any(|d| d.backend == BackendKind::Vulkan && !d.is_software)
    {
        return BackendKind::Vulkan;
    }

    BackendKind::Cpu
}

fn run_probe_cmd_timeout(bin: &str, args: &[&str], timeout: Duration) -> Option<(bool, String)> {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut managed = spawn_in_process_tree(&mut cmd).ok()?;
    let start = Instant::now();
    loop {
        match managed.child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = managed.force_kill_tree();
                    return Some((false, format!("timed out after {}s", timeout.as_secs())));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = managed.force_kill_tree();
                return None;
            }
        }
    }
    let out = managed.child.wait_with_output().ok()?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Some((out.status.success(), combined))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_devices_and_filters_software_renderers() {
        let sample = "\
Available devices:
  Vulkan0: llvmpipe (LLVM 19.1.0, 256 bits) (16000 MiB, 16000 MiB free)
  Vulkan1: AMD Radeon RX 7800 XT (16384 MiB, 15900 MiB free)
";
        let devs = parse_list_devices(sample);
        assert_eq!(devs.len(), 2);
        assert!(devs[0].is_software);
        assert!(!devs[1].is_software);
        assert_eq!(devs[1].vram_total_mb, Some(16384));
        assert_eq!(devs[1].vram_free_mb, Some(15900));
        assert_eq!(
            recommend_backend(&devs, &[BackendKind::Vulkan, BackendKind::Cpu], "linux"),
            BackendKind::Vulkan
        );
    }

    #[test]
    fn software_only_vulkan_falls_back_to_cpu() {
        let sample = "Available devices:\n  Vulkan0: llvmpipe (16000 MiB, 16000 MiB free)\n";
        let devs = parse_list_devices(sample);
        assert_eq!(
            recommend_backend(&devs, &[BackendKind::Vulkan, BackendKind::Cpu], "linux"),
            BackendKind::Cpu
        );
    }

    #[test]
    fn gpu_doctor_matches_rules_per_os() {
        let diags = diagnose_output("ggml_vulkan: no Vulkan devices found", "linux");
        assert!(diags.iter().any(|d| d.id == "vulkan_missing"));
        assert!(diags[0].fix.contains("mesa-vulkan-drivers"));

        let oom = diagnose_output("cudaMalloc failed: out of memory", "windows");
        assert!(oom.iter().any(|d| d.id == "vram_oom"));
    }
}
