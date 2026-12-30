//! Model downloader (`kodai models pull <hf_repo>[:quant]|<url>`) with
//! preflight size + disk-free checks, explicit confirmation, HTTP Range resume,
//! streaming SHA-256 verification, and GGUF metadata registration.

use std::io::Read;
use std::path::{Path, PathBuf};

use futures_util::StreamExt;
use reqwest::header::{CONTENT_LENGTH, CONTENT_RANGE, RANGE};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sysinfo::Disks;
use tokio::io::AsyncWriteExt;

use crate::error::ModelError;
use crate::gguf::parse_gguf_file;
use crate::registry::{now_unix_secs, ModelRecord, ModelRegistry};

const HASH_CHUNK_BYTES: usize = 64 * 1024;
const MODEL_CHUNK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Parsed user target passed to `kodai models pull`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullTarget {
    /// Direct HTTP(S) URL to a `.gguf` file.
    DirectUrl {
        /// Full URL.
        url: String,
        /// Destination filename.
        filename: String,
    },
    /// Hugging Face repository (`owner/repo[:quant]`).
    HuggingFace {
        /// Repository slug (`owner/repo`).
        repo: String,
        /// Desired quantization filter (defaults to `Q4_K_M`).
        quant: String,
    },
}

/// Resolved download metadata prior to confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadPreflight {
    /// Model ID to register in SQLite.
    pub model_id: String,
    /// Download URL.
    pub url: String,
    /// Destination file path inside `<data>/models/`.
    pub dest_path: PathBuf,
    /// Expected size in bytes (0 if server did not advertise Content-Length).
    pub size_bytes: u64,
    /// Expected SHA-256 hex digest (from HF LFS metadata or `--sha256`), if known.
    pub expected_sha256: Option<String>,
    /// Quantization label if known.
    pub quant: Option<String>,
}

#[derive(Debug, Deserialize)]
struct HfTreeEntry {
    #[serde(rename = "type")]
    entry_type: String,
    path: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    lfs: Option<HfLfsInfo>,
}

#[derive(Debug, Deserialize)]
struct HfLfsInfo {
    oid: String,
    #[serde(default)]
    size: Option<u64>,
}

/// Parse `<hf_repo>[:quant]` or `http(s)://...` into a [`PullTarget`].
pub fn parse_pull_target(spec: &str) -> Result<PullTarget, ModelError> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(ModelError::InvalidSpec {
            spec: spec.to_string(),
            reason: "model specification is empty".to_string(),
        });
    }
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        let stripped = trimmed
            .split('#')
            .next()
            .unwrap_or(trimmed)
            .split('?')
            .next()
            .unwrap_or(trimmed);
        let filename = stripped
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("model.gguf")
            .to_string();
        validate_model_filename(&filename, spec)?;
        return Ok(PullTarget::DirectUrl {
            url: trimmed.to_string(),
            filename,
        });
    }

    let (repo, quant) = match trimmed.split_once(':') {
        Some((r, q)) => (r.trim(), q.trim()),
        None => (trimmed, "Q4_K_M"),
    };
    let parts: Vec<&str> = repo.split('/').collect();
    if parts.len() != 2 || parts[0].is_empty() || parts[1].is_empty() {
        return Err(ModelError::InvalidSpec {
            spec: spec.to_string(),
            reason: "Hugging Face repo must be `<owner>/<repo>` optionally followed by `:<quant>`"
                .to_string(),
        });
    }
    if quant.is_empty() {
        return Err(ModelError::InvalidSpec {
            spec: spec.to_string(),
            reason: "quantization suffix after `:` cannot be empty".to_string(),
        });
    }

    Ok(PullTarget::HuggingFace {
        repo: repo.to_string(),
        quant: quant.to_string(),
    })
}

/// Resolve a Hugging Face repository (using `hf_base`, e.g. `https://huggingface.co`) into a concrete `.gguf` download.
pub async fn resolve_hf_download(
    client: &reqwest::Client,
    hf_base: &str,
    repo: &str,
    quant: &str,
    models_dir: &Path,
) -> Result<DownloadPreflight, ModelError> {
    let api_url = format!(
        "{}/api/models/{repo}/tree/main",
        hf_base.trim_end_matches('/')
    );
    let resp = client
        .get(&api_url)
        .send()
        .await
        .map_err(|err| ModelError::Download {
            url: api_url.clone(),
            reason: err.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(ModelError::Download {
            url: api_url,
            reason: format!("HTTP {}", resp.status()),
        });
    }
    let entries: Vec<HfTreeEntry> = resp.json().await.map_err(|err| ModelError::Download {
        url: api_url.clone(),
        reason: format!("invalid Hugging Face tree JSON: {err}"),
    })?;

    let gguf_files: Vec<&HfTreeEntry> = entries
        .iter()
        .filter(|e| e.entry_type == "file" && e.path.to_ascii_lowercase().ends_with(".gguf"))
        .collect();
    if gguf_files.is_empty() {
        return Err(ModelError::InvalidSpec {
            spec: format!("{repo}:{quant}"),
            reason: "no `.gguf` files found in repository `main` branch".to_string(),
        });
    }

    let quant_lower = quant.to_ascii_lowercase();
    let Some(chosen) = gguf_files
        .iter()
        .copied()
        .find(|e| e.path.to_ascii_lowercase().contains(&quant_lower))
    else {
        let available: Vec<&str> = gguf_files.iter().map(|e| e.path.as_str()).take(8).collect();
        return Err(ModelError::InvalidSpec {
            spec: format!("{repo}:{quant}"),
            reason: format!(
                "no `.gguf` file matching quant '{quant}' found. Available: {}",
                available.join(", ")
            ),
        });
    };

    let filename = Path::new(&chosen.path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("model.gguf")
        .to_string();
    validate_model_filename(&filename, &format!("{repo}:{quant}"))?;
    let size_bytes = chosen
        .lfs
        .as_ref()
        .and_then(|l| l.size)
        .or(chosen.size)
        .unwrap_or(0);
    let expected_sha256 = chosen
        .lfs
        .as_ref()
        .map(|l| l.oid.trim().to_ascii_lowercase())
        .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()));

    let download_url = format!(
        "{}/{repo}/resolve/main/{}",
        hf_base.trim_end_matches('/'),
        chosen.path
    );
    let model_id = derive_model_id(&filename);
    Ok(DownloadPreflight {
        model_id,
        url: download_url,
        dest_path: models_dir.join(&filename),
        size_bytes,
        expected_sha256,
        quant: Some(quant.to_string()),
    })
}

/// Prepare preflight info for a `PullTarget` (querying HF metadata or sending a `HEAD` request).
pub async fn preflight_pull(
    client: &reqwest::Client,
    target: &PullTarget,
    models_dir: &Path,
    hf_base: Option<&str>,
    override_sha256: Option<String>,
) -> Result<DownloadPreflight, ModelError> {
    let mut pre = match target {
        PullTarget::HuggingFace { repo, quant } => {
            let base = hf_base.unwrap_or("https://huggingface.co");
            resolve_hf_download(client, base, repo, quant, models_dir).await?
        }
        PullTarget::DirectUrl { url, filename } => {
            let mut size_bytes = 0_u64;
            if let Ok(head) = client.head(url).send().await {
                if let Some(len) = head
                    .headers()
                    .get("x-linked-size")
                    .or_else(|| head.headers().get(CONTENT_LENGTH))
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    size_bytes = len;
                }
            }
            DownloadPreflight {
                model_id: derive_model_id(filename),
                url: url.clone(),
                dest_path: models_dir.join(filename),
                size_bytes,
                expected_sha256: None,
                quant: None,
            }
        }
    };
    if let Some(sha) = override_sha256 {
        pre.expected_sha256 = Some(sha.trim().to_ascii_lowercase());
    }
    check_disk_space(&pre.dest_path, pre.size_bytes)?;
    Ok(pre)
}

/// Execute preflight -> explicit user confirmation -> Range-resumable download ->
/// SHA-256 verification -> GGUF metadata parse -> SQLite registration.
pub async fn pull_model<F>(
    client: &reqwest::Client,
    registry: &ModelRegistry,
    models_dir: &Path,
    spec: &str,
    hf_base: Option<&str>,
    override_sha256: Option<String>,
    confirm: F,
) -> Result<ModelRecord, ModelError>
where
    F: FnOnce(&DownloadPreflight) -> Result<bool, ModelError>,
{
    let target = parse_pull_target(spec)?;
    let pre = preflight_pull(client, &target, models_dir, hf_base, override_sha256).await?;
    if !confirm(&pre)? {
        return Err(ModelError::DownloadCancelled {
            reason: "confirmation declined by user".to_string(),
        });
    }

    download_model_with_resume(client, &pre).await?;
    let actual_sha = compute_file_sha256(&pre.dest_path)?;
    if let Some(expected) = &pre.expected_sha256 {
        if &actual_sha != expected {
            let _ = std::fs::remove_file(&pre.dest_path);
            return Err(ModelError::ChecksumMismatch {
                path: pre.dest_path.clone(),
                expected: expected.clone(),
                actual: actual_sha,
            });
        }
    }

    let meta = parse_gguf_file(&pre.dest_path)?;
    let record = ModelRecord {
        id: pre.model_id,
        path: pre.dest_path,
        sha256_hex: actual_sha,
        quant: meta.quant_label.or(pre.quant),
        size_bytes: meta.size_bytes,
        family: meta.architecture,
        ctx_advertised: meta.context_length,
        last_used: now_unix_secs(),
    };
    registry.upsert(&record)?;
    Ok(record)
}

async fn download_model_with_resume(
    client: &reqwest::Client,
    pre: &DownloadPreflight,
) -> Result<(), ModelError> {
    if let Some(parent) = pre.dest_path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| ModelError::Io {
            op: "create models directory",
            source,
        })?;
    }
    let part_path = pre.dest_path.with_extension("gguf.part");
    let existing = std::fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);

    let mut req = client.get(&pre.url);
    if existing > 0 {
        req = req.header(RANGE, format!("bytes={existing}-"));
    }
    let resp = req.send().await.map_err(|err| ModelError::Download {
        url: pre.url.clone(),
        reason: err.to_string(),
    })?;
    let status = resp.status();
    if status.as_u16() == 416 && pre.size_bytes > 0 && existing == pre.size_bytes {
        std::fs::rename(&part_path, &pre.dest_path).map_err(|source| ModelError::Io {
            op: "finalize completed model download",
            source,
        })?;
        return Ok(());
    }
    if !status.is_success() {
        return Err(ModelError::Download {
            url: pre.url.clone(),
            reason: format!("HTTP {status}"),
        });
    }

    let append = status.as_u16() == 206
        && resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|cr| cr.starts_with(&format!("bytes {existing}-")));

    let mut out = if append {
        tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&part_path)
            .await
            .map_err(|source| ModelError::Io {
                op: "open .part model file for append",
                source,
            })?
    } else {
        tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&part_path)
            .await
            .map_err(|source| ModelError::Io {
                op: "create .part model file",
                source,
            })?
    };

    let mut stream = resp.bytes_stream();
    loop {
        let chunk_res = match tokio::time::timeout(MODEL_CHUNK_TIMEOUT, stream.next()).await {
            Ok(Some(res)) => res,
            Ok(None) => break,
            Err(_) => {
                return Err(ModelError::Download {
                    url: pre.url.clone(),
                    reason: format!(
                        "download stalled for {}s without receiving data",
                        MODEL_CHUNK_TIMEOUT.as_secs()
                    ),
                });
            }
        };
        let bytes = chunk_res.map_err(|err| ModelError::Download {
            url: pre.url.clone(),
            reason: err.to_string(),
        })?;
        out.write_all(&bytes)
            .await
            .map_err(|source| ModelError::Io {
                op: "write model download chunk",
                source,
            })?;
    }
    out.flush().await.map_err(|source| ModelError::Io {
        op: "flush model download",
        source,
    })?;
    drop(out);

    std::fs::rename(&part_path, &pre.dest_path).map_err(|source| ModelError::Io {
        op: "finalize downloaded model",
        source,
    })?;
    Ok(())
}

/// Compute lowercase hex SHA-256 of `path` using bounded streaming reads.
pub fn compute_file_sha256(path: &Path) -> Result<String, ModelError> {
    let mut f = std::fs::File::open(path).map_err(|source| ModelError::Io {
        op: "open model file for sha256",
        source,
    })?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; HASH_CHUNK_BYTES];
    loop {
        let n = f.read(&mut buf).map_err(|source| ModelError::Io {
            op: "read model file for sha256",
            source,
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok(hex)
}

/// Check free disk space for `path`.
pub fn check_disk_space(path: &Path, required_bytes: u64) -> Result<(), ModelError> {
    if required_bytes == 0 {
        return Ok(());
    }
    let mut probe = path;
    while !probe.exists() {
        match probe.parent() {
            Some(p) => probe = p,
            None => break,
        }
    }
    let disks = Disks::new_with_refreshed_list();
    let mut best_len = 0_usize;
    let mut best_avail = None;
    for disk in &disks {
        let mount = disk.mount_point();
        if probe.starts_with(mount) && mount.as_os_str().len() >= best_len {
            best_len = mount.as_os_str().len();
            best_avail = Some(disk.available_space());
        }
    }
    if let Some(avail) = best_avail {
        if avail < required_bytes {
            return Err(ModelError::InsufficientDisk {
                path: path.to_path_buf(),
                needed_bytes: required_bytes,
                available_bytes: avail,
            });
        }
    }
    Ok(())
}

fn validate_model_filename(filename: &str, spec: &str) -> Result<(), ModelError> {
    if filename.is_empty()
        || filename == "."
        || filename == ".."
        || filename.contains(['/', '\\', '\0'])
        || !filename.to_ascii_lowercase().ends_with(".gguf")
    {
        return Err(ModelError::InvalidSpec {
            spec: spec.to_string(),
            reason: format!("unsafe or non-GGUF filename '{filename}'"),
        });
    }
    Ok(())
}

fn derive_model_id(filename: &str) -> String {
    filename
        .strip_suffix(".gguf")
        .or_else(|| filename.strip_suffix(".GGUF"))
        .unwrap_or(filename)
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gguf::build_synthetic_gguf_v3;
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn parses_hf_and_url_targets() {
        assert_eq!(
            parse_pull_target("Qwen/Qwen2.5-Coder-3B-Instruct-GGUF:Q4_K_M").expect("hf"),
            PullTarget::HuggingFace {
                repo: "Qwen/Qwen2.5-Coder-3B-Instruct-GGUF".into(),
                quant: "Q4_K_M".into(),
            }
        );
        assert_eq!(
            parse_pull_target("Qwen/Qwen2.5-Coder-3B-Instruct-GGUF").expect("default quant"),
            PullTarget::HuggingFace {
                repo: "Qwen/Qwen2.5-Coder-3B-Instruct-GGUF".into(),
                quant: "Q4_K_M".into(),
            }
        );
        assert!(parse_pull_target("invalid-single-segment").is_err());
    }

    #[tokio::test]
    async fn pull_model_verifies_confirmation_resume_sha256_and_registers_gguf() {
        let tmp = TempDir::new().expect("tempdir");
        let reg = ModelRegistry::open_in_data_dir(tmp.path()).expect("db");
        let models_dir = tmp.path().join("models");
        std::fs::create_dir_all(&models_dir).expect("mkdir");

        let gguf = build_synthetic_gguf_v3("qwen2", "QwenTest", 15, 16_384, 24, 16, 4, 2048, None);
        let mut hasher = Sha256::new();
        hasher.update(&gguf);
        let sha_hex: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();

        // Pre-seed first 16 bytes of `.gguf.part` to test Range resume!
        let part_path = models_dir.join("qwen-test-q4_k_m.gguf.part");
        std::fs::write(&part_path, &gguf[..16]).expect("seed part");

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let gguf_clone = gguf.clone();
        let sha_clone = sha_hex.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let payload = gguf_clone.clone();
                let sha = sha_clone.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0_u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let line = req.lines().next().unwrap_or("");
                    if line.starts_with("GET /api/models/") {
                        let tree = serde_json::json!([
                            {
                                "type": "file",
                                "path": "qwen-test-q4_k_m.gguf",
                                "size": payload.len(),
                                "lfs": { "oid": sha, "size": payload.len() }
                            }
                        ])
                        .to_string();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            tree.len(),
                            tree
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    } else if line.contains("/resolve/main/") {
                        let mut offset = 0_usize;
                        for l in req.lines() {
                            if let Some(r) = l
                                .strip_prefix("range: bytes=")
                                .or_else(|| l.strip_prefix("Range: bytes="))
                            {
                                if let Some(num) = r.trim().strip_suffix('-') {
                                    offset = num.parse().unwrap_or(0);
                                }
                            }
                        }
                        let slice = &payload[offset..];
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                            slice.len(),
                            offset,
                            payload.len() - 1,
                            payload.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(slice).await;
                    }
                });
            }
        });

        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("client");
        let hf_base = format!("http://{addr}");

        // Declining confirmation must cancel before download.
        let cancelled = pull_model(
            &client,
            &reg,
            &models_dir,
            "org/qwen-gguf:Q4_K_M",
            Some(&hf_base),
            None,
            |_| Ok(false),
        )
        .await;
        assert!(matches!(
            cancelled,
            Err(ModelError::DownloadCancelled { .. })
        ));

        // Approving confirmation resumes download, verifies SHA-256, parses GGUF, and registers in SQLite.
        let rec = pull_model(
            &client,
            &reg,
            &models_dir,
            "org/qwen-gguf:Q4_K_M",
            Some(&hf_base),
            None,
            |pre| {
                assert_eq!(pre.size_bytes, gguf.len() as u64);
                Ok(true)
            },
        )
        .await
        .expect("pull ok");

        assert_eq!(rec.id, "qwen-test-q4_k_m");
        assert_eq!(rec.sha256_hex, sha_hex);
        assert_eq!(rec.family.as_deref(), Some("qwen2"));
        assert_eq!(rec.ctx_advertised, Some(16_384));
        assert!(reg.get("qwen-test-q4_k_m").expect("get").is_some());
    }
}
