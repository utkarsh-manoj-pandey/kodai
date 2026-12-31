//! Basic `kodai tune` benchmark runner and `BackendProfile` persistence (K10 v0).

use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use kodai_providers::{CompletionRequest, LlmProvider, Message, Role, StreamEvent};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::error::EngineError;
use crate::hardware::DeviceInfo;
use crate::manifest::{
    atomic_write_file, read_file_to_string_capped, BackendKind, MAX_CONFIG_FILE_BYTES,
};

/// Ranked backend benchmark entry stored in [`BackendProfile`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RankedBackend {
    /// Backend kind.
    pub backend: BackendKind,
    /// Optional device name.
    pub device_name: String,
    /// Measured prompt-processing tokens/sec.
    pub pp_tok_s: f64,
    /// Measured generation tokens/sec.
    pub tg_tok_s: f64,
    /// Engine startup/load time in milliseconds.
    pub load_ms: u64,
    /// Recommended GPU layers (`0` for CPU).
    pub ngl: u32,
}

/// Persisted benchmark ranking (`<data>/backend_profile.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BackendProfile {
    /// Ranked list of working backends, fastest generation speed first.
    pub ranked: Vec<RankedBackend>,
    /// Unix timestamp (seconds) when measured.
    pub measured_at: u64,
    /// Fingerprint of GPU devices + OS/arch + engine version to trigger re-tune on change.
    pub driver_fingerprint: String,
}

impl BackendProfile {
    /// Default file path inside Kodai's data directory.
    #[must_use]
    pub fn profile_path(data_dir: &Path) -> PathBuf {
        data_dir.join("backend_profile.json")
    }

    /// Compute a deterministic fingerprint from devices + engine version.
    #[must_use]
    pub fn compute_fingerprint(devices: &[DeviceInfo], engine_version: &str) -> String {
        let mut parts: Vec<String> = devices
            .iter()
            .map(|d| {
                format!(
                    "{}:{}:{}",
                    d.backend,
                    d.name,
                    d.driver.as_deref().unwrap_or("")
                )
            })
            .collect();
        parts.sort();
        format!(
            "{}/{}/{}|{}",
            std::env::consts::OS,
            std::env::consts::ARCH,
            engine_version,
            parts.join(";")
        )
    }

    /// Rank candidates descending by finite `tg_tok_s` (sanitizing NaN/Inf to `-inf`),
    /// breaking ties in favor of GPU over CPU.
    pub fn sort_ranked(entries: &mut [RankedBackend]) {
        entries.sort_by(|a, b| {
            let a_tg = if a.tg_tok_s.is_finite() {
                a.tg_tok_s
            } else {
                f64::NEG_INFINITY
            };
            let b_tg = if b.tg_tok_s.is_finite() {
                b.tg_tok_s
            } else {
                f64::NEG_INFINITY
            };
            b_tg.total_cmp(&a_tg)
                .then_with(|| (a.backend == BackendKind::Cpu).cmp(&(b.backend == BackendKind::Cpu)))
        });
    }

    /// Load a saved profile from disk if present (capped at 4 MiB).
    pub fn load(data_dir: &Path) -> Result<Option<Self>, EngineError> {
        let path = Self::profile_path(data_dir);
        if !path.exists() {
            return Ok(None);
        }
        let raw =
            read_file_to_string_capped(&path, MAX_CONFIG_FILE_BYTES, "read backend_profile.json")?;
        let parsed = serde_json::from_str(&raw).map_err(|err| EngineError::ManifestInvalid {
            reason: format!("invalid backend profile '{}': {err}", path.display()),
        })?;
        Ok(Some(parsed))
    }

    /// Save this profile atomically to `<data>/backend_profile.json`.
    pub fn save(&self, data_dir: &Path) -> Result<PathBuf, EngineError> {
        std::fs::create_dir_all(data_dir).map_err(|source| EngineError::Io {
            op: "create data dir for backend profile",
            source,
        })?;
        let path = Self::profile_path(data_dir);
        let raw =
            serde_json::to_string_pretty(self).map_err(|err| EngineError::ManifestInvalid {
                reason: format!("serialize backend profile: {err}"),
            })?;
        atomic_write_file(&path, raw.as_bytes(), "write backend profile")?;
        Ok(path)
    }
}

/// Measure prompt/generation throughput for a single running provider instance.
pub async fn benchmark_provider(
    provider: &dyn LlmProvider,
    backend: BackendKind,
    device_name: String,
    load_ms: u64,
    ngl: u32,
) -> Result<RankedBackend, EngineError> {
    let prompt_text = "Write a single Rust function `fn add(a: i32, b: i32) -> i32` and stop.";
    let prompt_tokens = provider
        .count_tokens(prompt_text)
        .await
        .map(|t| t.tokens as f64)
        .unwrap_or(20.0);

    let req = CompletionRequest {
        messages: vec![Message::text(Role::User, prompt_text)],
        max_tokens: 64,
        temperature: 0.0,
        seed: Some(42),
        cancellation: CancellationToken::new(),
        ..CompletionRequest::default()
    };

    let t0 = Instant::now();
    let mut first_token_at: Option<Instant> = None;
    let mut gen_chunks = 0_u64;
    let mut usage_gen = 0_u64;

    let mut stream = provider
        .complete(req)
        .await
        .map_err(|err| EngineError::StartupFailed {
            backend: backend.to_string(),
            reason: format!("benchmark completion failed: {err}"),
            hint: "check engine logs or run `kodai doctor --gpu`.".to_string(),
        })?;

    while let Some(ev) = stream.next().await {
        match ev {
            Ok(StreamEvent::TextDelta(_)) => {
                if first_token_at.is_none() {
                    first_token_at = Some(Instant::now());
                }
                gen_chunks += 1;
            }
            Ok(StreamEvent::Usage(u)) => {
                if u.completion_tokens > 0 {
                    usage_gen = u.completion_tokens;
                }
            }
            Ok(StreamEvent::Done { .. }) => break,
            Ok(_) => {}
            Err(err) => {
                return Err(EngineError::StartupFailed {
                    backend: backend.to_string(),
                    reason: format!("benchmark stream error: {err}"),
                    hint: "retry benchmark or try CPU backend.".to_string(),
                });
            }
        }
    }

    let total_elapsed = t0.elapsed();
    let ttft = first_token_at
        .map(|t| t.duration_since(t0))
        .unwrap_or(total_elapsed)
        .as_secs_f64()
        .max(0.001);
    let gen_dur = first_token_at
        .map(|t| Instant::now().duration_since(t))
        .unwrap_or(total_elapsed)
        .as_secs_f64()
        .max(0.001);

    let gen_tokens = (if usage_gen > 0 { usage_gen } else { gen_chunks }).max(1) as f64;
    let pp_tok_s = (prompt_tokens / ttft * 10.0).round() / 10.0;
    let tg_tok_s = (gen_tokens / gen_dur * 10.0).round() / 10.0;

    Ok(RankedBackend {
        backend,
        device_name,
        pp_tok_s,
        tg_tok_s,
        load_ms,
        ngl,
    })
}

/// Helper returning current Unix timestamp in seconds.
#[must_use]
pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn profile_sorts_and_persists_round_trip() {
        let tmp = TempDir::new().expect("tempdir");
        let mut ranked = vec![
            RankedBackend {
                backend: BackendKind::Cpu,
                device_name: "CPU".into(),
                pp_tok_s: 20.0,
                tg_tok_s: 8.5,
                load_ms: 400,
                ngl: 0,
            },
            RankedBackend {
                backend: BackendKind::Vulkan,
                device_name: "Intel Arc".into(),
                pp_tok_s: 120.0,
                tg_tok_s: 42.0,
                load_ms: 650,
                ngl: 99,
            },
        ];
        BackendProfile::sort_ranked(&mut ranked);
        assert_eq!(ranked[0].backend, BackendKind::Vulkan);

        let profile = BackendProfile {
            ranked,
            measured_at: 1_700_000_000,
            driver_fingerprint: "fp1".into(),
        };
        profile.save(tmp.path()).expect("save");
        let loaded = BackendProfile::load(tmp.path())
            .expect("load")
            .expect("some");
        assert_eq!(loaded, profile);

        // Non-finite speeds must rank below finite ones.
        let mut with_nan = vec![
            RankedBackend {
                backend: BackendKind::Vulkan,
                device_name: "Bad".into(),
                pp_tok_s: 0.0,
                tg_tok_s: f64::NAN,
                load_ms: 0,
                ngl: 0,
            },
            RankedBackend {
                backend: BackendKind::Cpu,
                device_name: "Good".into(),
                pp_tok_s: 10.0,
                tg_tok_s: 5.0,
                load_ms: 100,
                ngl: 0,
            },
            RankedBackend {
                backend: BackendKind::Metal,
                device_name: "Inf".into(),
                pp_tok_s: 0.0,
                tg_tok_s: f64::INFINITY,
                load_ms: 0,
                ngl: 0,
            },
        ];
        BackendProfile::sort_ranked(&mut with_nan);
        assert_eq!(with_nan[0].device_name, "Good");
    }
}
