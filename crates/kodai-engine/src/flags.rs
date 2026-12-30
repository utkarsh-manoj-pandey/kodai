//! Version-pinned CLI flag adapter for `llama-server` with `--help` drift check.

use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

use crate::error::EngineError;

/// Canonical engine launch parameters translated by [`EngineFlags`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineParams {
    /// Path to GGUF model file.
    pub model_path: PathBuf,
    /// Loopback bind host (always `127.0.0.1`).
    pub host: String,
    /// Listen port.
    pub port: u16,
    /// Per-launch random API key (used when `api_key_file` is `None`).
    pub api_key: String,
    /// Optional path to a `0600` file containing the API key (`--api-key-file`),
    /// avoiding exposing secrets in process argv (`/proc/<pid>/cmdline`).
    pub api_key_file: Option<PathBuf>,
    /// Context window size (`0` = use model default).
    pub ctx_size: Option<u32>,
    /// GPU layer offload count (`None` = `"auto"`, `Some(0)` = CPU only).
    pub gpu_layers: Option<u32>,
    /// KV cache quantization type (`f16`, `q8_0`, `q4_0`).
    pub kv_cache_type: Option<String>,
    /// CPU thread count (`None` = engine auto).
    pub threads: Option<u32>,
    /// Logical batch size.
    pub batch_size: Option<u32>,
    /// Explicit `--device` argument (e.g. `"none"` for CPU-only).
    pub device: Option<String>,
    /// Model load mode (`auto`, `mmap`, `mlock`).
    pub load_mode: Option<String>,
    /// Enable prompt prefix caching (`--cache-prompt` / `--no-cache-prompt`).
    pub cache_prompt: bool,
    /// Optional slot save directory for KV snapshots.
    pub slot_save_path: Option<PathBuf>,
    /// Enable Jinja chat template processing.
    pub jinja: bool,
    /// Number of parallel server slots.
    pub parallel: Option<u32>,
    /// Disable network downloads inside llama-server.
    pub offline: bool,
    /// Disable built-in web UI.
    pub no_webui: bool,
}

impl EngineParams {
    /// Create conservative defaults for a local loopback launch.
    #[must_use]
    pub fn new(model_path: PathBuf, port: u16, api_key: String) -> Self {
        Self {
            model_path,
            host: "127.0.0.1".to_string(),
            port,
            api_key,
            api_key_file: None,
            ctx_size: Some(4096),
            gpu_layers: None,
            kv_cache_type: None,
            threads: None,
            batch_size: None,
            device: None,
            load_mode: Some("auto".to_string()),
            cache_prompt: true,
            slot_save_path: None,
            jinja: true,
            parallel: Some(1),
            offline: true,
            no_webui: true,
        }
    }
}

/// Pinned CLI flag adapter for `llama-server` (verified against build `b12110` `--help`).
pub struct EngineFlags;

/// Required flags checked by [`EngineFlags::verify_help`].
pub const REQUIRED_HELP_FLAGS: &[&str] = &[
    "--model",
    "--host",
    "--port",
    "--api-key",
    "--api-key-file",
    "--ctx-size",
    "--n-gpu-layers",
    "--cache-type-k",
    "--cache-type-v",
    "--threads",
    "--batch-size",
    "--device",
    "--list-devices",
    "--load-mode",
    "--cache-prompt",
    "--slot-save-path",
    "--jinja",
    "--parallel",
    "--offline",
    "--no-webui",
];

impl EngineFlags {
    /// Translate [`EngineParams`] into an argv vector for `llama-server`.
    #[must_use]
    pub fn to_argv(params: &EngineParams) -> Vec<String> {
        let mut args = Vec::with_capacity(24);
        args.push("--model".to_string());
        args.push(params.model_path.to_string_lossy().into_owned());

        args.push("--host".to_string());
        args.push(params.host.clone());

        args.push("--port".to_string());
        args.push(params.port.to_string());

        if let Some(key_file) = &params.api_key_file {
            args.push("--api-key-file".to_string());
            args.push(key_file.to_string_lossy().into_owned());
        } else {
            args.push("--api-key".to_string());
            args.push(params.api_key.clone());
        }

        if let Some(ctx) = params.ctx_size {
            args.push("--ctx-size".to_string());
            args.push(ctx.to_string());
        }

        match params.gpu_layers {
            Some(ngl) => {
                args.push("--n-gpu-layers".to_string());
                args.push(ngl.to_string());
            }
            None => {
                args.push("--n-gpu-layers".to_string());
                args.push("auto".to_string());
            }
        }

        if let Some(kv) = &params.kv_cache_type {
            if !kv.eq_ignore_ascii_case("auto") {
                args.push("--cache-type-k".to_string());
                args.push(kv.clone());
                args.push("--cache-type-v".to_string());
                args.push(kv.clone());
            }
        }

        if let Some(threads) = params.threads {
            args.push("--threads".to_string());
            args.push(threads.to_string());
        }

        if let Some(batch) = params.batch_size {
            args.push("--batch-size".to_string());
            args.push(batch.to_string());
        }

        if let Some(dev) = &params.device {
            args.push("--device".to_string());
            args.push(dev.clone());
        }

        if let Some(lm) = &params.load_mode {
            args.push("--load-mode".to_string());
            args.push(lm.clone());
        }

        args.push(if params.cache_prompt {
            "--cache-prompt".to_string()
        } else {
            "--no-cache-prompt".to_string()
        });

        if let Some(slot_dir) = &params.slot_save_path {
            args.push("--slot-save-path".to_string());
            args.push(slot_dir.to_string_lossy().into_owned());
        }

        args.push(if params.jinja {
            "--jinja".to_string()
        } else {
            "--no-jinja".to_string()
        });

        if let Some(parallel) = params.parallel {
            args.push("--parallel".to_string());
            args.push(parallel.to_string());
        }

        if params.offline {
            args.push("--offline".to_string());
        }

        if params.no_webui {
            args.push("--no-webui".to_string());
        }

        args
    }

    /// Check `<binary> --help` output for every flag required by [`EngineFlags`].
    #[must_use]
    pub fn missing_flags_in_help(help_output: &str) -> Vec<String> {
        REQUIRED_HELP_FLAGS
            .iter()
            .filter(|flag| !help_output.contains(**flag))
            .map(|flag| (*flag).to_string())
            .collect()
    }

    /// Execute `<binary> --help` and detect any flag drift against the pinned flag table.
    pub fn verify_help(binary: &Path) -> Result<Vec<String>, EngineError> {
        let out = Command::new(binary)
            .arg("--help")
            .output()
            .map_err(|source| EngineError::Io {
                op: "run engine --help",
                source,
            })?;
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let missing = Self::missing_flags_in_help(&combined);
        if !missing.is_empty() {
            return Err(EngineError::FlagDrift {
                binary: binary.to_path_buf(),
                missing,
            });
        }
        Ok(REQUIRED_HELP_FLAGS
            .iter()
            .map(|s| (*s).to_string())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_argv_emits_expected_flags() {
        let mut params = EngineParams::new(PathBuf::from("/tmp/m.gguf"), 12345, "secret".into());
        params.kv_cache_type = Some("q8_0".into());
        params.gpu_layers = Some(16);
        params.device = Some("none".into());
        let argv = EngineFlags::to_argv(&params);
        assert!(argv.windows(2).any(|w| w == ["--port", "12345"]));
        assert!(argv.windows(2).any(|w| w == ["--n-gpu-layers", "16"]));
        assert!(argv.windows(2).any(|w| w == ["--cache-type-k", "q8_0"]));
        assert!(argv.windows(2).any(|w| w == ["--cache-type-v", "q8_0"]));
        assert!(argv.windows(2).any(|w| w == ["--device", "none"]));
        assert!(argv.contains(&"--offline".to_string()));
        assert!(argv.contains(&"--no-webui".to_string()));
    }

    #[test]
    fn verifies_real_llama_server_help_if_present() {
        if let Some(bin) = crate::manifest::find_system_llama_server() {
            let verified = EngineFlags::verify_help(&bin).expect("verify llama-server --help");
            assert_eq!(verified.len(), REQUIRED_HELP_FLAGS.len());
        }
    }
}
