//! Model downloader (`kodai models pull <hf_repo>[:quant]|<url>`) with
//! preflight size + disk-free checks, explicit confirmation, HTTP Range resume,
//! streaming SHA-256 verification, and GGUF metadata registration.

use std::io::Read;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{CONTENT_LENGTH, CONTENT_RANGE, ETAG, IF_RANGE, RANGE};
use reqwest::redirect::Policy;
use reqwest::Url;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sysinfo::Disks;
use tokio::io::AsyncWriteExt;

use crate::error::ModelError;
use crate::gguf::parse_gguf_file;
use crate::registry::{now_unix_secs, ModelRecord, ModelRegistry};

const HASH_CHUNK_BYTES: usize = 64 * 1024;
const MODEL_CHUNK_TIMEOUT: Duration = Duration::from_secs(60);
/// Maximum Hugging Face tree JSON body read into memory (4 MiB).
const MAX_HF_TREE_BYTES: usize = 4 * 1024 * 1024;
/// Fallback streaming download cap when remote size is unknown (64 GiB).
const MAX_UNKNOWN_MODEL_BYTES: u64 = 64 * 1024 * 1024 * 1024;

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
        validate_download_url(trimmed).map_err(|reason| ModelError::InvalidSpec {
            spec: spec.to_string(),
            reason,
        })?;
        let parsed = Url::parse(trimmed).map_err(|e| ModelError::InvalidSpec {
            spec: spec.to_string(),
            reason: format!("invalid URL: {e}"),
        })?;
        let filename = parsed
            .path_segments()
            .and_then(|mut s| s.next_back())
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
    if parts.len() != 2 {
        return Err(ModelError::InvalidSpec {
            spec: spec.to_string(),
            reason: "Hugging Face repo must be `<owner>/<repo>` optionally followed by `:<quant>`"
                .to_string(),
        });
    }
    validate_hf_slug(parts[0], "owner", spec)?;
    validate_hf_slug(parts[1], "repo", spec)?;
    validate_hf_slug(quant, "quant", spec)?;

    Ok(PullTarget::HuggingFace {
        repo: repo.to_string(),
        quant: quant.to_string(),
    })
}

/// Resolve a Hugging Face repository (using `hf_base`, e.g. `https://huggingface.co`) into a concrete `.gguf` download.
pub async fn resolve_hf_download(
    _client: &reqwest::Client,
    hf_base: &str,
    repo: &str,
    quant: &str,
    models_dir: &Path,
) -> Result<DownloadPreflight, ModelError> {
    let spec = format!("{repo}:{quant}");
    let parts: Vec<&str> = repo.split('/').collect();
    if parts.len() != 2 {
        return Err(ModelError::InvalidSpec {
            spec,
            reason: "Hugging Face repo must be `<owner>/<repo>`".to_string(),
        });
    }
    validate_hf_slug(parts[0], "owner", &spec)?;
    validate_hf_slug(parts[1], "repo", &spec)?;
    validate_hf_slug(quant, "quant", &spec)?;

    let orig_is_loopback =
        validate_download_url(hf_base).map_err(|reason| ModelError::Download {
            url: hf_base.to_string(),
            reason,
        })?;
    let safe_client = build_safe_download_client(orig_is_loopback)?;

    let api_url = format!(
        "{}/api/models/{repo}/tree/main?recursive=true",
        hf_base.trim_end_matches('/')
    );
    let resp = safe_client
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
    let body_bytes = read_body_capped(resp, MAX_HF_TREE_BYTES)
        .await
        .map_err(|reason| ModelError::Download {
            url: api_url.clone(),
            reason,
        })?;
    let entries: Vec<HfTreeEntry> =
        serde_json::from_slice(&body_bytes).map_err(|err| ModelError::Download {
            url: api_url.clone(),
            reason: format!("invalid Hugging Face tree JSON: {err}"),
        })?;

    let gguf_files: Vec<&HfTreeEntry> = entries
        .iter()
        .filter(|e| e.entry_type == "file" && e.path.to_ascii_lowercase().ends_with(".gguf"))
        .collect();
    if gguf_files.is_empty() {
        return Err(ModelError::InvalidSpec {
            spec,
            reason: "no `.gguf` files found in repository `main` branch".to_string(),
        });
    }

    let quant_lower = quant.to_ascii_lowercase();
    // Prefer exact quant token match (`-`, `_`, `.` delimiters) before substring fallback.
    let chosen = gguf_files
        .iter()
        .copied()
        .find(|e| has_exact_quant_token(&e.path, &quant_lower))
        .or_else(|| {
            gguf_files
                .iter()
                .copied()
                .find(|e| e.path.to_ascii_lowercase().contains(&quant_lower))
        });
    let Some(chosen) = chosen else {
        let available: Vec<&str> = gguf_files.iter().map(|e| e.path.as_str()).take(8).collect();
        return Err(ModelError::InvalidSpec {
            spec,
            reason: format!(
                "no `.gguf` file matching quant '{quant}' found. Available: {}",
                available.join(", ")
            ),
        });
    };

    let encoded_path = validate_and_encode_hf_path(&chosen.path, &spec)?;
    let raw_basename = Path::new(&chosen.path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("model.gguf");
    let duplicate_basename = gguf_files
        .iter()
        .filter(|e| Path::new(&e.path).file_name().and_then(|s| s.to_str()) == Some(raw_basename))
        .count()
        > 1;
    let filename = if duplicate_basename || chosen.path.contains('/') {
        let flattened = chosen.path.replace('/', "--");
        format!("{}--{}--{flattened}", parts[0], parts[1])
    } else {
        raw_basename.to_string()
    };
    validate_model_filename(&filename, &spec)?;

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
        .filter(|h| is_valid_sha256_hex(h));

    let download_url = format!(
        "{}/{repo}/resolve/main/{encoded_path}",
        hf_base.trim_end_matches('/')
    );
    let dest_path = models_dir.join(&filename);
    if dest_path.exists() {
        eprintln!(
            "warning: destination file '{}' already exists; it will only be replaced after SHA-256 and GGUF verification",
            dest_path.display()
        );
    }
    let model_id = derive_model_id(&filename);
    Ok(DownloadPreflight {
        model_id,
        url: download_url,
        dest_path,
        size_bytes,
        expected_sha256,
        quant: Some(quant.to_string()),
    })
}

/// Prepare preflight info for a `PullTarget` (querying HF metadata, sending `HEAD`,
/// and falling back to `Range: bytes=0-0` if `HEAD` fails or omits size).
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
            let orig_is_loopback =
                validate_download_url(url).map_err(|reason| ModelError::Download {
                    url: url.clone(),
                    reason,
                })?;
            let safe_client = build_safe_download_client(orig_is_loopback)?;
            let mut size_bytes = 0_u64;
            if let Ok(head) = safe_client.head(url).send().await {
                if head.status().is_success() {
                    if let Some(len) = extract_header_size(head.headers()) {
                        size_bytes = len;
                    }
                }
            }
            if size_bytes == 0 {
                if let Ok(probe) = safe_client.get(url).header(RANGE, "bytes=0-0").send().await {
                    if probe.status().as_u16() == 206 {
                        if let Some(cr) = probe
                            .headers()
                            .get(CONTENT_RANGE)
                            .and_then(|v| v.to_str().ok())
                        {
                            if let Some((_, _, Some(total))) = parse_content_range(cr) {
                                size_bytes = total;
                            }
                        }
                    } else if probe.status().is_success() {
                        if let Some(len) = extract_header_size(probe.headers()) {
                            size_bytes = len;
                        }
                    }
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
        let normalized = sha.trim().to_ascii_lowercase();
        if !is_valid_sha256_hex(&normalized) {
            return Err(ModelError::InvalidSpec {
                spec: sha,
                reason: "expected SHA-256 checksum must be 64 ASCII hex characters".to_string(),
            });
        }
        pre.expected_sha256 = Some(normalized);
    }
    check_disk_space(&pre.dest_path, pre.size_bytes)?;
    Ok(pre)
}

/// Execute preflight -> explicit user confirmation -> Range-resumable download to `.part` ->
/// SHA-256 verification on `.part` -> GGUF metadata parse on `.part` -> atomic rename -> SQLite registration.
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
    if let Some(expected) = &pre.expected_sha256 {
        if !is_valid_sha256_hex(expected) {
            return Err(ModelError::InvalidSpec {
                spec: expected.clone(),
                reason: "expected SHA-256 checksum must be 64 ASCII hex characters".to_string(),
            });
        }
    }
    if !confirm(&pre)? {
        return Err(ModelError::DownloadCancelled {
            reason: "confirmation declined by user".to_string(),
        });
    }

    let part_path = pre.dest_path.with_extension("gguf.part");
    let etag_path = pre.dest_path.with_extension("gguf.etag");
    download_model_with_resume(client, &pre, &part_path, &etag_path).await?;

    // Verify SHA-256 on `.part` BEFORE renaming over any existing `.gguf`.
    let actual_sha = compute_file_sha256(&part_path)?;
    if let Some(expected) = &pre.expected_sha256 {
        if &actual_sha != expected {
            let _ = std::fs::remove_file(&part_path);
            let _ = std::fs::remove_file(&etag_path);
            return Err(ModelError::ChecksumMismatch {
                path: pre.dest_path.clone(),
                expected: expected.clone(),
                actual: actual_sha,
            });
        }
    }

    // Parse GGUF metadata on `.part` BEFORE renaming so corrupt files never clobber live models.
    let meta = match parse_gguf_file(&part_path) {
        Ok(m) => m,
        Err(err) => {
            let _ = std::fs::remove_file(&part_path);
            let _ = std::fs::remove_file(&etag_path);
            return Err(err);
        }
    };

    let _ = std::fs::remove_file(&etag_path);
    std::fs::rename(&part_path, &pre.dest_path).map_err(|source| ModelError::Io {
        op: "finalize verified downloaded model",
        source,
    })?;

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
    _client: &reqwest::Client,
    pre: &DownloadPreflight,
    part_path: &Path,
    etag_path: &Path,
) -> Result<(), ModelError> {
    let orig_is_loopback =
        validate_download_url(&pre.url).map_err(|reason| ModelError::Download {
            url: pre.url.clone(),
            reason,
        })?;
    let safe_client = build_safe_download_client(orig_is_loopback)?;

    if let Some(parent) = pre.dest_path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| ModelError::Io {
            op: "create models directory",
            source,
        })?;
    }
    let existing = std::fs::metadata(part_path).map(|m| m.len()).unwrap_or(0);
    let max_bytes = if pre.size_bytes > 0 {
        pre.size_bytes
    } else {
        MAX_UNKNOWN_MODEL_BYTES
    };

    let mut req = safe_client.get(&pre.url);
    if existing > 0 {
        req = req.header(RANGE, format!("bytes={existing}-"));
        if let Ok(etag) = std::fs::read_to_string(etag_path) {
            let trimmed = etag.trim();
            if !trimmed.is_empty() && !trimmed.contains(['\r', '\n']) {
                req = req.header(IF_RANGE, trimmed);
            }
        }
    }
    let resp = req.send().await.map_err(|err| ModelError::Download {
        url: pre.url.clone(),
        reason: err.to_string(),
    })?;
    let status = resp.status();
    if status.as_u16() == 416 && pre.size_bytes > 0 && existing == pre.size_bytes {
        return Ok(());
    }
    if !status.is_success() {
        return Err(ModelError::Download {
            url: pre.url.clone(),
            reason: format!("HTTP {status}"),
        });
    }

    let resp_etag = resp
        .headers()
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains(['\r', '\n']))
        .map(str::to_string);

    let append = if status.as_u16() == 206 {
        let cr_str = resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| ModelError::Download {
                url: pre.url.clone(),
                reason: "HTTP 206 response missing Content-Range header".to_string(),
            })?;
        let (start, end, total) =
            parse_content_range(cr_str).ok_or_else(|| ModelError::Download {
                url: pre.url.clone(),
                reason: format!("invalid Content-Range header '{cr_str}'"),
            })?;
        if start != existing {
            return Err(ModelError::Download {
                url: pre.url.clone(),
                reason: format!(
                    "mismatched HTTP 206 Content-Range start (expected {existing}, got {start})"
                ),
            });
        }
        if let Some(total_len) = total {
            if pre.size_bytes > 0 && total_len != pre.size_bytes {
                return Err(ModelError::Download {
                    url: pre.url.clone(),
                    reason: format!(
                        "mismatched HTTP 206 total length (expected {}, got {total_len})",
                        pre.size_bytes
                    ),
                });
            }
            if total_len > max_bytes {
                return Err(ModelError::Download {
                    url: pre.url.clone(),
                    reason: format!("remote model size {total_len} exceeds cap {max_bytes}"),
                });
            }
        }
        if end.saturating_add(1) > max_bytes {
            return Err(ModelError::Download {
                url: pre.url.clone(),
                reason: format!("Content-Range end {end} exceeds cap {max_bytes}"),
            });
        }
        true
    } else {
        false
    };

    if let Some(etag) = resp_etag {
        let _ = std::fs::write(etag_path, etag.as_bytes());
    } else if !append {
        let _ = std::fs::remove_file(etag_path);
    }

    let mut out = if append {
        tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(part_path)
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
            .open(part_path)
            .await
            .map_err(|source| ModelError::Io {
                op: "create .part model file",
                source,
            })?
    };

    let mut written_bytes = if append { existing } else { 0 };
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
        written_bytes = written_bytes.saturating_add(bytes.len() as u64);
        if written_bytes > max_bytes {
            drop(out);
            let _ = std::fs::remove_file(part_path);
            let _ = std::fs::remove_file(etag_path);
            return Err(ModelError::Download {
                url: pre.url.clone(),
                reason: format!("download exceeded maximum allowed size ({max_bytes} bytes)"),
            });
        }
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
    out.sync_all().await.map_err(|source| ModelError::Io {
        op: "sync model download",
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

/// Check free disk space for `path` (canonicalizing closest existing ancestor).
pub fn check_disk_space(path: &Path, required_bytes: u64) -> Result<(), ModelError> {
    if required_bytes == 0 {
        eprintln!(
            "warning: skipping disk space check for '{}' because remote size is unknown",
            path.display()
        );
        return Ok(());
    }
    let mut probe = path;
    while !probe.exists() {
        match probe.parent() {
            Some(p) if !p.as_os_str().is_empty() => probe = p,
            _ => break,
        }
    }
    let canon_probe = std::fs::canonicalize(probe).unwrap_or_else(|_| probe.to_path_buf());
    let disks = Disks::new_with_refreshed_list();
    let mut best_len = 0_usize;
    let mut best_avail = None;
    for disk in &disks {
        let mount = std::fs::canonicalize(disk.mount_point())
            .unwrap_or_else(|_| disk.mount_point().to_path_buf());
        if canon_probe.starts_with(&mount) && mount.as_os_str().len() >= best_len {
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
    } else {
        eprintln!(
            "warning: could not determine mount point for disk space check on '{}'",
            canon_probe.display()
        );
    }
    Ok(())
}

fn validate_hf_slug(segment: &str, label: &str, spec: &str) -> Result<(), ModelError> {
    if segment.is_empty() || segment == "." || segment == ".." {
        return Err(ModelError::InvalidSpec {
            spec: spec.to_string(),
            reason: format!("invalid Hugging Face {label} '{segment}'"),
        });
    }
    if !segment
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(ModelError::InvalidSpec {
            spec: spec.to_string(),
            reason: format!("Hugging Face {label} '{segment}' contains disallowed characters"),
        });
    }
    Ok(())
}

fn validate_and_encode_hf_path(path: &str, spec: &str) -> Result<String, ModelError> {
    if path.is_empty()
        || path.starts_with('/')
        || path.contains(['\\', '\0', ':', '?', '#'])
        || path.chars().any(char::is_control)
    {
        return Err(ModelError::InvalidSpec {
            spec: spec.to_string(),
            reason: format!("unsafe path '{path}' returned by Hugging Face tree API"),
        });
    }
    let mut encoded_segments = Vec::new();
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(ModelError::InvalidSpec {
                spec: spec.to_string(),
                reason: format!("invalid path segment '{seg}' in Hugging Face entry '{path}'"),
            });
        }
        let mut enc = String::with_capacity(seg.len());
        for b in seg.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                enc.push(b as char);
            } else {
                enc.push_str(&format!("%{b:02X}"));
            }
        }
        encoded_segments.push(enc);
    }
    Ok(encoded_segments.join("/"))
}

fn has_exact_quant_token(path: &str, quant_lower: &str) -> bool {
    let fname = Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(path);
    let stem = fname
        .strip_suffix(".gguf")
        .or_else(|| fname.strip_suffix(".GGUF"))
        .unwrap_or(fname)
        .to_ascii_lowercase();
    stem.split(['-', '.', ' ']).any(|tok| tok == quant_lower)
        || stem.contains(&format!("-{quant_lower}"))
        || stem.contains(&format!(".{quant_lower}"))
        || stem.ends_with(&format!("_{quant_lower}"))
}

fn is_valid_sha256_hex(hex: &str) -> bool {
    hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_loopback_host(host: &str) -> bool {
    let trimmed = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    trimmed == "localhost" || trimmed.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn is_disallowed_redirect_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let oct = v4.octets();
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.is_multicast()
                || oct[0] == 0
                || (oct[0] == 100 && (64..=127).contains(&oct[1]))
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_disallowed_redirect_ip(IpAddr::V4(mapped));
            }
            let segs = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (segs[0] & 0xfe00) == 0xfc00
                || (segs[0] & 0xffc0) == 0xfe80
        }
    }
}

fn is_disallowed_redirect_host(host: &str) -> bool {
    let trimmed = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    trimmed == "localhost"
        || trimmed.ends_with(".localhost")
        || trimmed
            .parse::<IpAddr>()
            .is_ok_and(is_disallowed_redirect_ip)
}

fn validate_download_url(raw: &str) -> Result<bool, String> {
    let parsed = Url::parse(raw).map_err(|e| format!("invalid URL: {e}"))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| "URL must include a host".to_string())?;
    let loopback = is_loopback_host(host);
    match parsed.scheme() {
        "https" => Ok(loopback),
        "http" if loopback => Ok(true),
        "http" => Err("plain HTTP is only allowed for loopback hosts; use https://".to_string()),
        other => Err(format!("unsupported URL scheme '{other}' (expected https)")),
    }
}

fn build_safe_download_client(orig_is_loopback: bool) -> Result<reqwest::Client, ModelError> {
    let policy = Policy::custom(move |attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        let next = attempt.url();
        let Some(host) = next.host_str() else {
            return attempt.error("redirect URL missing host");
        };
        match next.scheme() {
            "https" => {
                if !orig_is_loopback && is_disallowed_redirect_host(host) {
                    return attempt.error("blocked redirect to private or loopback host");
                }
                attempt.follow()
            }
            "http" if orig_is_loopback && is_loopback_host(host) => attempt.follow(),
            "http" => attempt.error("blocked HTTPS-to-HTTP or non-loopback HTTP redirect"),
            _ => attempt.error("blocked redirect to unsupported URL scheme"),
        }
    });
    let mut builder = reqwest::Client::builder()
        .redirect(policy)
        .connect_timeout(Duration::from_secs(30));
    if orig_is_loopback {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|err| ModelError::Download {
        url: "<client>".to_string(),
        reason: format!("failed to build download HTTP client: {err}"),
    })
}

fn parse_content_range(header: &str) -> Option<(u64, u64, Option<u64>)> {
    let rest = header.trim().strip_prefix("bytes ")?;
    let (range_part, total_part) = rest.split_once('/')?;
    let (start_s, end_s) = range_part.split_once('-')?;
    let start: u64 = start_s.trim().parse().ok()?;
    let end: u64 = end_s.trim().parse().ok()?;
    if end < start {
        return None;
    }
    let total = if total_part.trim() == "*" {
        None
    } else {
        Some(total_part.trim().parse::<u64>().ok()?)
    };
    Some((start, end, total))
}

fn extract_header_size(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get("x-linked-size")
        .or_else(|| headers.get(CONTENT_LENGTH))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
}

async fn read_body_capped(resp: reqwest::Response, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(max_bytes.min(4096));
    let mut stream = resp.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|e| e.to_string())?;
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!("response exceeded {max_bytes} byte safety cap"));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

fn validate_model_filename(filename: &str, spec: &str) -> Result<(), ModelError> {
    let stem = filename
        .split('.')
        .next()
        .unwrap_or(filename)
        .trim_end_matches([' ', '.'])
        .to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "CONIN$"
            | "CONOUT$"
            | "CLOCK$"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if filename.is_empty()
        || filename == "."
        || filename == ".."
        || reserved
        || filename.contains(['/', '\\', '\0', ':'])
        || filename.chars().any(char::is_control)
        || filename.ends_with([' ', '.'])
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
        assert!(parse_pull_target("org/../repo:Q4_K_M").is_err());
        assert!(parse_pull_target("org/repo?x=1:Q4_K_M").is_err());
        assert!(parse_pull_target("org/repo:Q4%20K").is_err());
        assert!(parse_pull_target("http://example.com/model.gguf").is_err());
        assert!(parse_pull_target("https://example.com/CON.gguf").is_err());
        assert!(parse_pull_target("https://example.com/m.gguf:ads").is_err());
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
