//! Hardware detection, `--list-devices` parsing, and GPU Doctor diagnostics.

use std::io::{ErrorKind, Read};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use kodai_sandbox::spawn_in_process_tree;

use serde::{Deserialize, Serialize};
use sysinfo::System;

use crate::manifest::{backend_impl, BackendKind};

/// Maximum output bytes captured from diagnostic subprocesses (1 MiB).
const MAX_PROBE_OUTPUT_BYTES: usize = 1024 * 1024;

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

struct CompiledGpuDoctorRule {
    id: String,
    signatures_lower: Vec<String>,
    cause: String,
    linux_fix: Option<String>,
    windows_fix: Option<String>,
    macos_fix: Option<String>,
    default_fix: String,
}

impl CompiledGpuDoctorRule {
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

fn gpu_doctor_rules() -> &'static [CompiledGpuDoctorRule] {
    static RULES: OnceLock<Vec<CompiledGpuDoctorRule>> = OnceLock::new();
    RULES.get_or_init(|| {
        let Ok(parsed) = toml::from_str::<GpuDoctorFile>(EMBEDDED_GPU_DOCTOR_TOML) else {
            return Vec::new();
        };
        parsed
            .rule
            .into_iter()
            .map(|r: GpuDoctorRule| CompiledGpuDoctorRule {
                id: r.id,
                signatures_lower: r
                    .signatures
                    .into_iter()
                    .map(|s| s.to_ascii_lowercase())
                    .collect(),
                cause: r.cause,
                linux_fix: r.linux_fix,
                windows_fix: r.windows_fix,
                macos_fix: r.macos_fix,
                default_fix: r.default_fix,
            })
            .collect()
    })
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
    let has_section_header = output
        .lines()
        .any(|l| l.trim().eq_ignore_ascii_case("available devices:"));
    let mut in_section = !has_section_header;
    let mut devices = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.eq_ignore_ascii_case("available devices:") {
            in_section = true;
            continue;
        }
        if !in_section || trimmed.eq_ignore_ascii_case("(none)") {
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
        if !digits_str.is_empty() && !digits_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let index = if digits_str.is_empty() {
            None
        } else {
            digits_str.parse::<usize>().ok()
        };
        let rest_trim = rest.trim();
        if rest_trim.is_empty() || is_diagnostic_error_line(rest_trim) {
            continue;
        }
        let (name, vram_total_mb, vram_free_mb) = parse_device_name_and_vram(rest_trim);
        if name.is_empty() {
            continue;
        }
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

fn is_diagnostic_error_line(rest: &str) -> bool {
    let lower = rest.to_ascii_lowercase();
    lower.starts_with("failed")
        || lower.starts_with("error")
        || lower.starts_with("warning")
        || lower.starts_with("unable")
        || lower.starts_with("cannot")
        || lower.starts_with("could not")
        || lower.starts_with("no ")
        || lower.starts_with("unavailable")
        || lower.starts_with("unsupported")
        || lower.contains("failed to initialize")
        || lower.contains("not found")
        || lower.contains("out of memory")
}

fn parse_device_name_and_vram(raw: &str) -> (String, Option<u64>, Option<u64>) {
    if raw.ends_with(')') {
        if let Some(open_idx) = find_matching_open_paren(raw) {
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

fn find_matching_open_paren(s: &str) -> Option<usize> {
    let mut depth = 0_usize;
    for (idx, ch) in s.char_indices().rev() {
        match ch {
            ')' => depth += 1,
            '(' => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_mib(s: &str) -> Option<u64> {
    let mut num_str = String::new();
    let mut saw_dot = false;
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            num_str.push(ch);
        } else if ch == '.' && !saw_dot && !num_str.is_empty() {
            saw_dot = true;
            num_str.push(ch);
        } else if !num_str.is_empty() {
            break;
        }
    }
    let val: f64 = num_str.trim_end_matches('.').parse().ok()?;
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    let mib = if s.contains("gib") || s.contains("gb") {
        val * 1024.0
    } else if s.contains("mib") || s.contains("mb") {
        val
    } else {
        return None;
    };
    Some(mib.round() as u64)
}

/// Match `text` (engine stderr, `--list-devices` output, or probe text) against `rules/gpu_doctor.toml`.
#[must_use]
pub fn diagnose_output(text: &str, os: &str) -> Vec<GpuDiagnostic> {
    let lower = text.to_ascii_lowercase();
    let mut out = Vec::new();
    for rule in gpu_doctor_rules() {
        if rule
            .signatures_lower
            .iter()
            .any(|sig| lower.contains(sig.as_str()))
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
    let mut devices = if let Some(bin) = engine_bin {
        match run_cmd_bounded_timeout(
            bin,
            &["--list-devices"],
            Duration::from_secs(10),
            MAX_PROBE_OUTPUT_BYTES,
        ) {
            Ok(out) => {
                let text = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                raw_text.push_str(&text);
                if out.status.success() {
                    parse_list_devices(&text)
                } else {
                    Vec::new()
                }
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
        if let Ok(out) = run_cmd_bounded_timeout(
            Path::new(bin),
            args,
            Duration::from_secs(5),
            MAX_PROBE_OUTPUT_BYTES,
        ) {
            let ok = out.status.success();
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            if ok {
                populate_drivers_from_probe(bin, &combined, &mut devices);
            } else {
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

fn populate_drivers_from_probe(tool: &str, output: &str, devices: &mut [DeviceInfo]) {
    match tool {
        "nvidia-smi" => {
            for line in output.lines() {
                let parts: Vec<&str> = line.split(',').map(str::trim).collect();
                if parts.len() >= 3 && !parts[2].is_empty() {
                    let gpu_name = parts[0].to_ascii_lowercase();
                    let driver = parts[2].to_string();
                    for dev in devices.iter_mut() {
                        if dev.driver.is_none()
                            && (dev.name.to_ascii_lowercase().contains(&gpu_name)
                                || gpu_name.contains(&dev.name.to_ascii_lowercase())
                                || dev.backend == BackendKind::Cuda)
                        {
                            dev.driver = Some(format!("nvidia {driver}"));
                        }
                    }
                }
            }
        }
        "vulkaninfo" => {
            let mut driver_info: Option<String> = None;
            let mut driver_ver: Option<String> = None;
            for line in output.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix("driverInfo") {
                    if let Some((_, val)) = rest.split_once('=') {
                        let v = val.trim();
                        if !v.is_empty() {
                            driver_info = Some(v.to_string());
                        }
                    }
                } else if let Some(rest) = trimmed.strip_prefix("driverVersion") {
                    if let Some((_, val)) = rest.split_once('=') {
                        let v = val.trim();
                        if !v.is_empty() {
                            driver_ver = Some(v.to_string());
                        }
                    }
                }
            }
            if let Some(drv) = driver_info.or(driver_ver) {
                for dev in devices.iter_mut() {
                    if dev.backend == BackendKind::Vulkan
                        && dev.driver.is_none()
                        && !dev.is_software
                    {
                        dev.driver = Some(drv.clone());
                    }
                }
            }
        }
        _ => {}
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

/// Execute `program` with `args` inside a process tree, draining stdout and stderr
/// concurrently with bounded memory caps so full pipe buffers cannot deadlock.
pub fn run_cmd_bounded_timeout(
    program: &Path,
    args: &[&str],
    timeout: Duration,
    max_bytes: usize,
) -> std::io::Result<Output> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut managed = spawn_in_process_tree(&mut cmd)?;

    let stdout_pipe = managed.child.stdout.take();
    let stderr_pipe = managed.child.stderr.take();

    let stdout_thread =
        stdout_pipe.map(|r| std::thread::spawn(move || drain_bounded(r, max_bytes)));
    let stderr_thread =
        stderr_pipe.map(|r| std::thread::spawn(move || drain_bounded(r, max_bytes)));

    let start = Instant::now();
    let status = loop {
        match managed.child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = managed.force_kill_tree();
                    let _ = managed.child.wait();
                    if let Some(t) = stdout_thread {
                        let _ = t.join();
                    }
                    if let Some(t) = stderr_thread {
                        let _ = t.join();
                    }
                    return Err(std::io::Error::new(
                        ErrorKind::TimedOut,
                        format!(
                            "command '{}' timed out after {}s",
                            program.display(),
                            timeout.as_secs()
                        ),
                    ));
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(err) => {
                let _ = managed.force_kill_tree();
                return Err(err);
            }
        }
    };

    let stdout = stdout_thread
        .and_then(|t| t.join().ok())
        .unwrap_or_default();
    let stderr = stderr_thread
        .and_then(|t| t.join().ok())
        .unwrap_or_default();

    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn drain_bounded<R: Read>(mut reader: R, max_bytes: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(max_bytes.min(4096));
    let mut buf = [0_u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if out.len() < max_bytes {
                    let take = (max_bytes - out.len()).min(n);
                    out.extend_from_slice(&buf[..take]);
                }
            }
        }
    }
    out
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

        // Tightened rules should not false-positive on unrelated words.
        assert!(diagnose_output("std::string value", "linux").is_empty());
        assert!(diagnose_output("syclone weather report", "linux").is_empty());

        // Metal/Vulkan/HIP/OpenCL OOM signatures match.
        for sig in [
            "VK_ERROR_OUT_OF_DEVICE_MEMORY",
            "hipErrorOutOfMemory",
            "Metal: out of memory",
            "CL_OUT_OF_DEVICE_MEMORY",
        ] {
            assert!(
                diagnose_output(sig, "linux")
                    .iter()
                    .any(|d| d.id == "vram_oom"),
                "expected vram_oom for {sig}"
            );
        }
    }

    #[test]
    fn parses_decimal_gib_nested_parens_and_skips_errors() {
        let sample = "\
ggml_vulkan: failed to initialize Vulkan
Vulkan: failed to initialize
Available devices:
  Vulkan0: Intel Arc (A770) (15.5 GiB (15872 MiB), 14.0 GiB free)
  CUDA0: failed to probe device
";
        let devs = parse_list_devices(sample);
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].name, "Intel Arc (A770)");
        assert_eq!(devs[0].vram_total_mb, Some(15_872));
        assert_eq!(devs[0].vram_free_mb, Some(14_336));
    }
}
