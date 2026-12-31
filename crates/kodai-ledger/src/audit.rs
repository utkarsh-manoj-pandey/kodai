//! Hash-chained, append-only JSONL audit log with size-capped rotation and verification.
//!
//! Single-writer semantics: one [`AuditLog`] writer should own a given directory at
//! a time (multi-process writers must coordinate externally).

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use kodai_safety::redact_secrets;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Default maximum size of a single audit log file before rotation (4 MiB).
pub const MAX_AUDIT_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum number of rotated audit archive files retained on disk.
pub const MAX_ROTATED_AUDIT_FILES: usize = 16;
/// Maximum single JSONL line length accepted when streaming audit files (1 MiB).
const MAX_AUDIT_LINE_BYTES: usize = 1024 * 1024;
/// Maximum `audit.anchor.json` size accepted (64 KiB).
const MAX_ANCHOR_BYTES: u64 = 64 * 1024;
/// Genesis `prev_hash` for the first audit log file.
pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";
/// Fsync every N appended records.
const FSYNC_EVERY_N: u64 = 8;

/// Monotonic temp-file suffix counter for atomic anchor writes.
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Errors returned by audit log operations.
#[derive(Debug, Error)]
pub enum AuditError {
    /// Underlying filesystem error.
    #[error(
        "Audit log I/O error at '{path}'.\n\
         Why: {source}\n\
         Try: verify directory permissions for the state/audit directory."
    )]
    Io {
        /// Path involved.
        path: PathBuf,
        /// Underlying error.
        source: std::io::Error,
    },

    /// JSON serialization/deserialization error.
    #[error(
        "Audit log serialization error.\n\
         Why: {message}\n\
         Try: inspect the audit file for corruption with `kodai audit verify`."
    )]
    Codec {
        /// Detail.
        message: String,
    },
}

/// Audit event payload variants.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AuditEventKind {
    /// Tool execution requested by model/agent.
    ToolRequest {
        /// Tool name.
        tool: String,
        /// Redacted argument summary.
        args_summary: String,
    },
    /// Policy decision for a tool request.
    ToolDecision {
        /// Tool name.
        tool: String,
        /// Decision (`allow`, `ask`, `deny`).
        decision: String,
        /// Reason or rule.
        reason: String,
    },
    /// Tool execution completed.
    ToolResult {
        /// Tool name.
        tool: String,
        /// True if succeeded.
        ok: bool,
        /// Redacted result summary.
        summary: String,
    },
    /// Explicit user or policy approval recorded.
    Approval {
        /// Who approved (`user`, `policy`, `cli`).
        who: String,
        /// What was approved.
        what: String,
        /// Rule or scope.
        rule: String,
    },
    /// Action blocked by safety policy.
    PolicyDenial {
        /// Tool or path.
        target: String,
        /// Denial reason.
        reason: String,
    },
    /// Run stopped due to budget exhaustion or loop detection.
    BudgetStop {
        /// Dimension or loop reason.
        reason: String,
    },
    /// Context taint transition.
    TaintTransition {
        /// New taint state.
        tainted: bool,
        /// Source or confirmation note.
        source: String,
    },
    /// Configuration or rule change.
    ConfigChange {
        /// Description of change.
        detail: String,
    },
}

/// A single hash-chained audit record written as one JSONL line.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuditRecord {
    /// Monotonic sequence number within the chain.
    pub seq: u64,
    /// Unix epoch seconds.
    pub timestamp_secs: u64,
    /// Optional session ID (redacted before hashing/writing).
    pub session_id: String,
    /// Previous record hash (or [`GENESIS_HASH`]).
    pub prev_hash: String,
    /// Event payload (redacted before hashing/writing).
    pub event: AuditEventKind,
    /// `sha256(prev_hash || canonical_json(seq, timestamp_secs, session_id, event))`.
    pub hash: String,
}

#[derive(Serialize)]
struct CanonicalBody<'a> {
    seq: u64,
    timestamp_secs: u64,
    session_id: &'a str,
    event: &'a AuditEventKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AuditHeader {
    header: bool,
    carry_hash: String,
    next_seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AuditAnchor {
    carry_hash: String,
    next_seq: u64,
}

/// Thread-safe, append-only, hash-chained audit logger.
#[derive(Debug, Clone)]
pub struct AuditLog {
    inner: Arc<Mutex<AuditState>>,
}

#[derive(Debug)]
struct AuditState {
    dir: PathBuf,
    active_path: PathBuf,
    file: File,
    current_bytes: u64,
    max_bytes: u64,
    prev_hash: String,
    next_seq: u64,
    writes_since_fsync: u64,
}

impl AuditLog {
    /// Open or create an audit log in `dir` with the default file size cap.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self, AuditError> {
        Self::open_with_max_bytes(dir, MAX_AUDIT_FILE_BYTES)
    }

    /// Open or create an audit log in `dir` rotating when exceeding `max_bytes`.
    pub fn open_with_max_bytes(dir: impl AsRef<Path>, max_bytes: u64) -> Result<Self, AuditError> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir).map_err(|e| AuditError::Io {
            path: dir.clone(),
            source: e,
        })?;

        let active_path = dir.join("audit.jsonl");
        let active_len = match fs::symlink_metadata(&active_path) {
            Ok(meta) => {
                if !meta.file_type().is_file() {
                    return Err(AuditError::Codec {
                        message: format!(
                            "active audit log '{}' is not a regular file",
                            active_path.display()
                        ),
                    });
                }
                Some(meta.len())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(AuditError::Io {
                    path: active_path,
                    source: e,
                });
            }
        };

        let (prev_hash, next_seq, current_bytes) = if let Some(len) = active_len.filter(|&l| l > 0)
        {
            let (h, s, _) = read_tail_state(&active_path)?;
            (h, s, len)
        } else {
            // Active file is missing or empty: resume from the latest rotated archive
            // or `audit.anchor.json` so the chain never silently resets to GENESIS_HASH.
            let rotated = collect_rotated_indexed(&dir)?;
            if let Some((_, latest_path)) = rotated.last() {
                let (h, s, _) = read_tail_state(latest_path)?;
                (h, s, 0)
            } else {
                let anchor_path = dir.join("audit.anchor.json");
                if anchor_path.exists() {
                    let anchor = read_anchor(&anchor_path)?;
                    (anchor.carry_hash, anchor.next_seq, 0)
                } else {
                    (GENESIS_HASH.to_string(), 0, 0)
                }
            }
        };

        let file = open_append_private_regular(&active_path)?;
        restrict_file_mode_0600(&active_path);

        Ok(Self {
            inner: Arc::new(Mutex::new(AuditState {
                dir,
                active_path,
                file,
                current_bytes,
                max_bytes: max_bytes.max(512),
                prev_hash,
                next_seq,
                writes_since_fsync: 0,
            })),
        })
    }

    /// Append an [`AuditEventKind`] (redacting secrets before hashing and writing).
    ///
    /// Note: if `write_all` fails mid-record (e.g., `ENOSPC`), in-memory state is not
    /// advanced and `verify_audit_dir` will flag any truncated trailing line.
    pub fn append(
        &self,
        session_id: &str,
        event: AuditEventKind,
    ) -> Result<AuditRecord, AuditError> {
        let mut guard = self.inner.lock().map_err(|_| AuditError::Codec {
            message: "audit log mutex poisoned".to_string(),
        })?;

        let redacted_session_id = redact_secrets(session_id);
        let redacted_event = redact_event(event);
        let timestamp_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        if guard.current_bytes >= guard.max_bytes {
            rotate_active_file(&mut guard)?;
        }

        let seq = guard.next_seq;
        let next_seq = seq.checked_add(1).ok_or_else(|| AuditError::Codec {
            message: "audit sequence counter overflow".to_string(),
        })?;
        let prev_hash = guard.prev_hash.clone();
        let hash = compute_record_hash(
            &prev_hash,
            seq,
            timestamp_secs,
            &redacted_session_id,
            &redacted_event,
        )?;

        let record = AuditRecord {
            seq,
            timestamp_secs,
            session_id: redacted_session_id,
            prev_hash,
            event: redacted_event,
            hash: hash.clone(),
        };

        let mut line = serde_json::to_string(&record).map_err(|e| AuditError::Codec {
            message: e.to_string(),
        })?;
        line.push('\n');

        guard
            .file
            .write_all(line.as_bytes())
            .map_err(|e| AuditError::Io {
                path: guard.active_path.clone(),
                source: e,
            })?;

        guard.current_bytes = guard.current_bytes.saturating_add(line.len() as u64);
        guard.prev_hash = hash;
        guard.next_seq = next_seq;
        guard.writes_since_fsync = guard.writes_since_fsync.saturating_add(1);

        if guard.writes_since_fsync >= FSYNC_EVERY_N {
            guard.file.sync_data().map_err(|e| AuditError::Io {
                path: guard.active_path.clone(),
                source: e,
            })?;
            guard.writes_since_fsync = 0;
        }

        Ok(record)
    }

    /// Flush and fsync the active audit file.
    pub fn sync(&self) -> Result<(), AuditError> {
        let guard = self.inner.lock().map_err(|_| AuditError::Codec {
            message: "audit log mutex poisoned".to_string(),
        })?;
        guard.file.sync_all().map_err(|e| AuditError::Io {
            path: guard.active_path.clone(),
            source: e,
        })
    }
}

/// Summary returned by [`verify_audit_dir`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditVerifyReport {
    /// Total records verified across all rotated and active files.
    pub records_verified: u64,
    /// Number of audit files inspected.
    pub files_checked: usize,
    /// True if the entire hash chain is intact.
    pub valid: bool,
    /// First detected tamper/truncation reason, if any.
    pub error: Option<String>,
}

/// Read audit records in `dir`, optionally filtering by `since_unix_secs`.
pub fn read_audit_records(
    dir: &Path,
    since_unix_secs: Option<u64>,
) -> Result<Vec<AuditRecord>, AuditError> {
    let files = collect_audit_files(dir)?;
    let mut out = Vec::new();
    for path in files {
        let f = open_read_regular(&path)?;
        let mut reader = BufReader::new(f);
        let mut line_no = 0usize;
        let mut buf = Vec::new();
        while read_line_bounded(&mut reader, &mut buf, MAX_AUDIT_LINE_BYTES, &path)? {
            let line = std::str::from_utf8(&buf).map_err(|e| AuditError::Codec {
                message: format!(
                    "invalid UTF-8 in '{}' line {}: {e}",
                    path.display(),
                    line_no + 1
                ),
            })?;
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.trim().is_empty() {
                line_no = line_no.saturating_add(1);
                continue;
            }
            if let Ok(hdr) = serde_json::from_str::<AuditHeader>(trimmed) {
                if line_no != 0 || !hdr.header {
                    return Err(AuditError::Codec {
                        message: format!(
                            "unexpected audit header in '{}' line {}",
                            path.display(),
                            line_no + 1
                        ),
                    });
                }
                line_no = line_no.saturating_add(1);
                continue;
            }
            let rec: AuditRecord =
                serde_json::from_str(trimmed).map_err(|e| AuditError::Codec {
                    message: format!("corrupt record in '{}': {e}", path.display()),
                })?;
            if since_unix_secs.is_none_or(|s| rec.timestamp_secs >= s) {
                out.push(rec);
            }
            line_no = line_no.saturating_add(1);
        }
    }
    Ok(out)
}

/// Verify hash-chain integrity across all audit files in `dir`.
pub fn verify_audit_dir(dir: &Path) -> Result<AuditVerifyReport, AuditError> {
    let files = collect_audit_files(dir)?;
    let anchor_path = dir.join("audit.anchor.json");
    let has_anchor = match fs::symlink_metadata(&anchor_path) {
        Ok(meta) => {
            if !meta.file_type().is_file() {
                return Ok(AuditVerifyReport {
                    records_verified: 0,
                    files_checked: files.len(),
                    valid: false,
                    error: Some(format!(
                        "audit anchor '{}' is not a regular file",
                        anchor_path.display()
                    )),
                });
            }
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            return Err(AuditError::Io {
                path: anchor_path,
                source: e,
            });
        }
    };

    if files.is_empty() {
        if has_anchor {
            return Ok(AuditVerifyReport {
                records_verified: 0,
                files_checked: 0,
                valid: false,
                error: Some("audit anchor exists but all audit log files are missing".to_string()),
            });
        }
        return Ok(AuditVerifyReport {
            records_verified: 0,
            files_checked: 0,
            valid: true,
            error: None,
        });
    }

    let (mut expected_prev, mut expected_seq) = if has_anchor {
        match read_anchor(&anchor_path) {
            Ok(anchor) => (anchor.carry_hash, anchor.next_seq),
            Err(e) => {
                return Ok(AuditVerifyReport {
                    records_verified: 0,
                    files_checked: files.len(),
                    valid: false,
                    error: Some(e.to_string()),
                });
            }
        }
    } else {
        (GENESIS_HASH.to_string(), 0u64)
    };
    let mut records_verified = 0u64;

    for path in &files {
        let f = match open_read_regular(path) {
            Ok(file) => file,
            Err(e) => {
                return Ok(AuditVerifyReport {
                    records_verified,
                    files_checked: files.len(),
                    valid: false,
                    error: Some(e.to_string()),
                });
            }
        };
        let mut reader = BufReader::new(f);
        let mut buf = Vec::new();
        let mut line_no = 0usize;

        loop {
            let has_line =
                match read_line_bounded(&mut reader, &mut buf, MAX_AUDIT_LINE_BYTES, path) {
                    Ok(v) => v,
                    Err(e) => {
                        return Ok(AuditVerifyReport {
                            records_verified,
                            files_checked: files.len(),
                            valid: false,
                            error: Some(e.to_string()),
                        });
                    }
                };
            if !has_line {
                break;
            }
            if !buf.ends_with(b"\n") {
                return Ok(AuditVerifyReport {
                    records_verified,
                    files_checked: files.len(),
                    valid: false,
                    error: Some(format!("truncated trailing line in '{}'", path.display())),
                });
            }
            let line = match std::str::from_utf8(&buf) {
                Ok(s) => s,
                Err(e) => {
                    return Ok(AuditVerifyReport {
                        records_verified,
                        files_checked: files.len(),
                        valid: false,
                        error: Some(format!(
                            "invalid UTF-8 in '{}' line {}: {e}",
                            path.display(),
                            line_no + 1
                        )),
                    });
                }
            };
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.trim().is_empty() {
                line_no = line_no.saturating_add(1);
                continue;
            }

            if let Ok(hdr) = serde_json::from_str::<AuditHeader>(trimmed) {
                if line_no != 0 {
                    return Ok(AuditVerifyReport {
                        records_verified,
                        files_checked: files.len(),
                        valid: false,
                        error: Some(format!(
                            "unexpected mid-file audit header in '{}' line {}",
                            path.display(),
                            line_no + 1
                        )),
                    });
                }
                if !hdr.header {
                    return Ok(AuditVerifyReport {
                        records_verified,
                        files_checked: files.len(),
                        valid: false,
                        error: Some(format!(
                            "invalid header marker (`header: false`) in '{}' line {}",
                            path.display(),
                            line_no + 1
                        )),
                    });
                }
                if hdr.carry_hash != expected_prev || hdr.next_seq != expected_seq {
                    return Ok(AuditVerifyReport {
                        records_verified,
                        files_checked: files.len(),
                        valid: false,
                        error: Some(format!(
                            "rotation header mismatch in '{}' line {}",
                            path.display(),
                            line_no + 1
                        )),
                    });
                }
                line_no = line_no.saturating_add(1);
                continue;
            }

            let rec: AuditRecord = match serde_json::from_str(trimmed) {
                Ok(r) => r,
                Err(e) => {
                    return Ok(AuditVerifyReport {
                        records_verified,
                        files_checked: files.len(),
                        valid: false,
                        error: Some(format!(
                            "invalid JSON in '{}' line {}: {e}",
                            path.display(),
                            line_no + 1
                        )),
                    });
                }
            };

            if rec.seq != expected_seq || rec.prev_hash != expected_prev {
                return Ok(AuditVerifyReport {
                    records_verified,
                    files_checked: files.len(),
                    valid: false,
                    error: Some(format!(
                        "chain break at seq {} (expected seq {expected_seq}) in '{}'",
                        rec.seq,
                        path.display()
                    )),
                });
            }

            let computed = compute_record_hash(
                &rec.prev_hash,
                rec.seq,
                rec.timestamp_secs,
                &rec.session_id,
                &rec.event,
            )?;
            if computed != rec.hash {
                return Ok(AuditVerifyReport {
                    records_verified,
                    files_checked: files.len(),
                    valid: false,
                    error: Some(format!(
                        "hash mismatch at seq {} in '{}' (record modified)",
                        rec.seq,
                        path.display()
                    )),
                });
            }

            let Some(next_expected) = expected_seq.checked_add(1) else {
                return Ok(AuditVerifyReport {
                    records_verified,
                    files_checked: files.len(),
                    valid: false,
                    error: Some("sequence number overflow in audit log".to_string()),
                });
            };
            expected_prev = rec.hash;
            expected_seq = next_expected;
            records_verified = records_verified.saturating_add(1);
            line_no = line_no.saturating_add(1);
        }
    }

    Ok(AuditVerifyReport {
        records_verified,
        files_checked: files.len(),
        valid: true,
        error: None,
    })
}

fn rotate_active_file(state: &mut AuditState) -> Result<(), AuditError> {
    state.file.sync_all().map_err(|e| AuditError::Io {
        path: state.active_path.clone(),
        source: e,
    })?;

    // Strictly monotonic rotation index: always `max_existing + 1`, never scanning
    // from 1 for gaps (which caused wrap-around past `MAX_ROTATED_AUDIT_FILES`).
    let existing = collect_rotated_indexed(&state.dir)?;
    let next_idx = existing
        .last()
        .map(|(idx, _)| idx)
        .copied()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| AuditError::Codec {
            message: "audit rotation index overflow".to_string(),
        })?;
    let candidate = state.dir.join(format!("audit.{next_idx:06}.jsonl"));
    fs::rename(&state.active_path, &candidate).map_err(|e| AuditError::Io {
        path: state.active_path.clone(),
        source: e,
    })?;

    // Cap total retained rotated files so audit logs cannot grow unboundedly on disk.
    // Abort pruning if reading the oldest file fails so we never delete a corrupt
    // file without first advancing `audit.anchor.json`.
    let mut rotated = collect_rotated_indexed(&state.dir)?;
    while rotated.len() > MAX_ROTATED_AUDIT_FILES {
        let (_, oldest) = rotated.remove(0);
        let (carry_hash, next_seq, _) = read_tail_state(&oldest)?;
        let anchor = AuditAnchor {
            carry_hash,
            next_seq,
        };
        write_anchor_atomic(&state.dir.join("audit.anchor.json"), &anchor)?;
        fs::remove_file(&oldest).map_err(|e| AuditError::Io {
            path: oldest,
            source: e,
        })?;
    }

    let mut new_file = open_append_private_regular(&state.active_path)?;
    restrict_file_mode_0600(&state.active_path);

    let header = AuditHeader {
        header: true,
        carry_hash: state.prev_hash.clone(),
        next_seq: state.next_seq,
    };
    let mut hline = serde_json::to_string(&header).map_err(|e| AuditError::Codec {
        message: e.to_string(),
    })?;
    hline.push('\n');
    new_file
        .write_all(hline.as_bytes())
        .map_err(|e| AuditError::Io {
            path: state.active_path.clone(),
            source: e,
        })?;
    new_file.sync_all().map_err(|e| AuditError::Io {
        path: state.active_path.clone(),
        source: e,
    })?;

    state.file = new_file;
    state.current_bytes = hline.len() as u64;
    state.writes_since_fsync = 0;
    Ok(())
}

fn read_tail_state(path: &Path) -> Result<(String, u64, u64), AuditError> {
    let meta = fs::symlink_metadata(path).map_err(|e| AuditError::Io {
        path: path.to_path_buf(),
        source: e,
    })?;
    if !meta.file_type().is_file() {
        return Err(AuditError::Codec {
            message: format!("audit file '{}' is not a regular file", path.display()),
        });
    }
    let f = open_read_regular(path)?;
    let mut reader = BufReader::new(f);
    let mut prev_hash = GENESIS_HASH.to_string();
    let mut next_seq = 0u64;
    let mut buf = Vec::new();
    let mut line_no = 0usize;

    while read_line_bounded(&mut reader, &mut buf, MAX_AUDIT_LINE_BYTES, path)? {
        let line = std::str::from_utf8(&buf).map_err(|e| AuditError::Codec {
            message: format!(
                "invalid UTF-8 in '{}' line {}: {e}",
                path.display(),
                line_no + 1
            ),
        })?;
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.trim().is_empty() {
            line_no = line_no.saturating_add(1);
            continue;
        }
        if let Ok(hdr) = serde_json::from_str::<AuditHeader>(trimmed) {
            if line_no != 0 || !hdr.header {
                return Err(AuditError::Codec {
                    message: format!(
                        "invalid audit header in '{}' line {}",
                        path.display(),
                        line_no + 1
                    ),
                });
            }
            prev_hash = hdr.carry_hash;
            next_seq = hdr.next_seq;
            line_no = line_no.saturating_add(1);
            continue;
        }
        let rec: AuditRecord = serde_json::from_str(trimmed).map_err(|e| AuditError::Codec {
            message: format!("corrupt audit record in '{}': {e}", path.display()),
        })?;
        prev_hash = rec.hash;
        next_seq = rec.seq.checked_add(1).ok_or_else(|| AuditError::Codec {
            message: format!("audit sequence overflow in '{}'", path.display()),
        })?;
        line_no = line_no.saturating_add(1);
    }

    Ok((prev_hash, next_seq, meta.len()))
}

fn read_line_bounded<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
    path: &Path,
) -> Result<bool, AuditError> {
    buf.clear();
    let limit = (max_bytes as u64).saturating_add(1);
    let n = reader
        .take(limit)
        .read_until(b'\n', buf)
        .map_err(|e| AuditError::Io {
            path: path.to_path_buf(),
            source: e,
        })?;
    if n == 0 {
        return Ok(false);
    }
    if buf.len() > max_bytes {
        return Err(AuditError::Codec {
            message: format!(
                "audit line in '{}' exceeds maximum length ({max_bytes} bytes)",
                path.display()
            ),
        });
    }
    Ok(true)
}

fn read_anchor(anchor_path: &Path) -> Result<AuditAnchor, AuditError> {
    let f = open_read_regular(anchor_path)?;
    let mut raw = Vec::new();
    f.take(MAX_ANCHOR_BYTES.saturating_add(1))
        .read_to_end(&mut raw)
        .map_err(|e| AuditError::Io {
            path: anchor_path.to_path_buf(),
            source: e,
        })?;
    if raw.len() as u64 > MAX_ANCHOR_BYTES {
        return Err(AuditError::Codec {
            message: format!("audit anchor '{}' exceeds max size", anchor_path.display()),
        });
    }
    serde_json::from_slice(&raw).map_err(|e| AuditError::Codec {
        message: format!("corrupt audit anchor '{}': {e}", anchor_path.display()),
    })
}

fn write_anchor_atomic(anchor_path: &Path, anchor: &AuditAnchor) -> Result<(), AuditError> {
    let parent = anchor_path.parent().ok_or_else(|| AuditError::Codec {
        message: "anchor path has no parent directory".to_string(),
    })?;
    let json = serde_json::to_vec(anchor).map_err(|e| AuditError::Codec {
        message: e.to_string(),
    })?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(
        ".audit.anchor.json.tmp-{}-{seq}",
        std::process::id()
    ));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut tmp = opts.open(&tmp_path).map_err(|e| AuditError::Io {
        path: tmp_path.clone(),
        source: e,
    })?;
    if let Err(e) = tmp.write_all(&json).and_then(|()| tmp.sync_all()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(AuditError::Io {
            path: tmp_path,
            source: e,
        });
    }
    drop(tmp);
    restrict_file_mode_0600(&tmp_path);
    if let Err(e) = fs::rename(&tmp_path, anchor_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(AuditError::Io {
            path: anchor_path.to_path_buf(),
            source: e,
        });
    }
    restrict_file_mode_0600(anchor_path);
    Ok(())
}

fn open_read_regular(path: &Path) -> Result<File, AuditError> {
    let pre = fs::symlink_metadata(path).map_err(|e| AuditError::Io {
        path: path.to_path_buf(),
        source: e,
    })?;
    if !pre.file_type().is_file() {
        return Err(AuditError::Codec {
            message: format!("refusing non-regular audit file '{}'", path.display()),
        });
    }
    let f = File::open(path).map_err(|e| AuditError::Io {
        path: path.to_path_buf(),
        source: e,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let post = f.metadata().map_err(|e| AuditError::Io {
            path: path.to_path_buf(),
            source: e,
        })?;
        if !post.file_type().is_file() || (pre.dev(), pre.ino()) != (post.dev(), post.ino()) {
            return Err(AuditError::Codec {
                message: format!(
                    "audit file '{}' changed identity during open",
                    path.display()
                ),
            });
        }
    }
    Ok(f)
}

fn open_append_private_regular(path: &Path) -> Result<File, AuditError> {
    let pre = match fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.file_type().is_file() {
                return Err(AuditError::Codec {
                    message: format!("refusing non-regular audit file '{}'", path.display()),
                });
            }
            Some(meta)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(AuditError::Io {
                path: path.to_path_buf(),
                source: e,
            });
        }
    };

    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let f = opts.open(path).map_err(|e| AuditError::Io {
        path: path.to_path_buf(),
        source: e,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let post = f.metadata().map_err(|e| AuditError::Io {
            path: path.to_path_buf(),
            source: e,
        })?;
        if !post.file_type().is_file() {
            return Err(AuditError::Codec {
                message: format!("audit file '{}' is not a regular file", path.display()),
            });
        }
        if let Some(pre_meta) = pre {
            if (pre_meta.dev(), pre_meta.ino()) != (post.dev(), post.ino()) {
                return Err(AuditError::Codec {
                    message: format!(
                        "audit file '{}' changed identity during open",
                        path.display()
                    ),
                });
            }
        }
    }
    #[cfg(not(unix))]
    let _ = pre;
    Ok(f)
}

fn collect_rotated_indexed(dir: &Path) -> Result<Vec<(u64, PathBuf)>, AuditError> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut rotated = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| AuditError::Io {
        path: dir.to_path_buf(),
        source: e,
    })? {
        let entry = entry.map_err(|e| AuditError::Io {
            path: dir.to_path_buf(),
            source: e,
        })?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Some(digits) = name_str
            .strip_prefix("audit.")
            .and_then(|s| s.strip_suffix(".jsonl"))
        {
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(idx) = digits.parse::<u64>() {
                    rotated.push((idx, entry.path()));
                }
            }
        }
    }
    rotated.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    Ok(rotated)
}

fn collect_audit_files(dir: &Path) -> Result<Vec<PathBuf>, AuditError> {
    let mut files: Vec<PathBuf> = collect_rotated_indexed(dir)?
        .into_iter()
        .map(|(_, p)| p)
        .collect();
    let active = dir.join("audit.jsonl");
    if fs::symlink_metadata(&active).is_ok() {
        files.push(active);
    }
    Ok(files)
}

fn restrict_file_mode_0600(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

fn compute_record_hash(
    prev_hash: &str,
    seq: u64,
    timestamp_secs: u64,
    session_id: &str,
    event: &AuditEventKind,
) -> Result<String, AuditError> {
    let body = CanonicalBody {
        seq,
        timestamp_secs,
        session_id,
        event,
    };
    let canonical = serde_json::to_string(&body).map_err(|e| AuditError::Codec {
        message: e.to_string(),
    })?;
    let mut hasher = Sha256::new();
    hasher.update(prev_hash.as_bytes());
    hasher.update(canonical.as_bytes());
    let digest = hasher.finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    Ok(out)
}

fn redact_event(event: AuditEventKind) -> AuditEventKind {
    match event {
        AuditEventKind::ToolRequest { tool, args_summary } => AuditEventKind::ToolRequest {
            tool: redact_secrets(&tool),
            args_summary: redact_secrets(&args_summary),
        },
        AuditEventKind::ToolDecision {
            tool,
            decision,
            reason,
        } => AuditEventKind::ToolDecision {
            tool: redact_secrets(&tool),
            decision: redact_secrets(&decision),
            reason: redact_secrets(&reason),
        },
        AuditEventKind::ToolResult { tool, ok, summary } => AuditEventKind::ToolResult {
            tool: redact_secrets(&tool),
            ok,
            summary: redact_secrets(&summary),
        },
        AuditEventKind::Approval { who, what, rule } => AuditEventKind::Approval {
            who: redact_secrets(&who),
            what: redact_secrets(&what),
            rule: redact_secrets(&rule),
        },
        AuditEventKind::PolicyDenial { target, reason } => AuditEventKind::PolicyDenial {
            target: redact_secrets(&target),
            reason: redact_secrets(&reason),
        },
        AuditEventKind::BudgetStop { reason } => AuditEventKind::BudgetStop {
            reason: redact_secrets(&reason),
        },
        AuditEventKind::TaintTransition { tainted, source } => AuditEventKind::TaintTransition {
            tainted,
            source: redact_secrets(&source),
        },
        AuditEventKind::ConfigChange { detail } => AuditEventKind::ConfigChange {
            detail: redact_secrets(&detail),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn verifies_intact_rotated_chain_and_redacts_secrets() {
        let dir = TempDir::new().expect("tempdir");
        let log = AuditLog::open_with_max_bytes(dir.path(), 512).expect("open");

        for i in 0..10 {
            log.append(
                "sess-1 sk-secret1234567890abcdef",
                AuditEventKind::ToolRequest {
                    tool: "shell".to_string(),
                    args_summary: format!("step {i} sk-secret1234567890abcdef"),
                },
            )
            .expect("append");
        }
        log.sync().expect("sync");

        let report = verify_audit_dir(dir.path()).expect("verify");
        assert!(report.valid, "expected valid chain: {report:?}");
        assert_eq!(report.records_verified, 10);
        assert!(report.files_checked >= 2, "expected rotation");

        let records = read_audit_records(dir.path(), None).expect("read");
        assert_eq!(records.len(), 10);
        for r in &records {
            assert!(!r.session_id.contains("sk-secret"));
            assert!(r.session_id.contains("[REDACTED]"));
            if let AuditEventKind::ToolRequest { args_summary, .. } = &r.event {
                assert!(!args_summary.contains("sk-secret"));
                assert!(args_summary.contains("[REDACTED]"));
            }
        }
    }

    #[test]
    fn rotates_past_cap_20_files_without_wrapping_index() {
        let dir = TempDir::new().expect("tempdir");
        let log = AuditLog::open_with_max_bytes(dir.path(), 512).expect("open");

        for i in 0..60 {
            log.append(
                "sess-rot",
                AuditEventKind::ConfigChange {
                    detail: format!("entry-{i}-{}", "x".repeat(200)),
                },
            )
            .expect("append");
        }
        log.sync().expect("sync");
        drop(log);

        let rotated = collect_rotated_indexed(dir.path()).expect("rotated");
        assert!(
            rotated.len() <= MAX_ROTATED_AUDIT_FILES,
            "rotated count {} exceeded cap",
            rotated.len()
        );
        let max_idx = rotated.last().map(|(i, _)| *i).unwrap_or(0);
        assert!(
            max_idx > MAX_ROTATED_AUDIT_FILES as u64,
            "expected rotation index > {MAX_ROTATED_AUDIT_FILES}, got {max_idx}"
        );
        assert!(dir.path().join("audit.anchor.json").exists());

        let report = verify_audit_dir(dir.path()).expect("verify");
        assert!(report.valid, "expected valid pruned chain: {report:?}");
    }

    #[test]
    fn resumes_from_anchor_or_rotated_when_active_file_is_missing() {
        let dir = TempDir::new().expect("tempdir");
        let log = AuditLog::open_with_max_bytes(dir.path(), 512).expect("open");
        for i in 0..10 {
            log.append(
                "sess-resume",
                AuditEventKind::ConfigChange {
                    detail: format!("msg-{i}-{}", "y".repeat(200)),
                },
            )
            .expect("append");
        }
        log.sync().expect("sync");
        drop(log);

        // Remove active file while rotated files remain; reopening must resume from
        // the latest rotated archive (not reset to seq 0 / GENESIS_HASH).
        let rotated = collect_rotated_indexed(dir.path()).expect("rotated");
        let latest_rotated = &rotated.last().expect("at least one rotated file").1;
        let (expected_prev, expected_seq, _) = read_tail_state(latest_rotated).expect("tail");
        assert!(expected_seq > 0);

        fs::remove_file(dir.path().join("audit.jsonl")).expect("rm active");
        let log2 = AuditLog::open_with_max_bytes(dir.path(), 512).expect("reopen");
        let rec = log2
            .append(
                "sess-resume",
                AuditEventKind::ConfigChange {
                    detail: "after-missing".to_string(),
                },
            )
            .expect("append after reopen");
        log2.sync().expect("sync");
        assert_eq!(rec.seq, expected_seq);
        assert_eq!(rec.prev_hash, expected_prev);
        let report = verify_audit_dir(dir.path()).expect("verify");
        assert!(report.valid, "expected valid resumed chain: {report:?}");

        // Also verify resuming solely from `audit.anchor.json` when active & rotated are gone.
        let anchor_dir = TempDir::new().expect("anchor tempdir");
        let anchor = AuditAnchor {
            carry_hash: "a".repeat(64),
            next_seq: 42,
        };
        write_anchor_atomic(&anchor_dir.path().join("audit.anchor.json"), &anchor)
            .expect("write anchor");
        let log3 = AuditLog::open(anchor_dir.path()).expect("open with anchor");
        let rec3 = log3
            .append(
                "sess-anchor",
                AuditEventKind::ConfigChange {
                    detail: "from-anchor".to_string(),
                },
            )
            .expect("append from anchor");
        log3.sync().expect("sync");
        assert_eq!(rec3.seq, 42);
        assert_eq!(rec3.prev_hash, "a".repeat(64));
        let report3 = verify_audit_dir(anchor_dir.path()).expect("verify anchor");
        assert!(
            report3.valid,
            "expected valid anchor-resumed chain: {report3:?}"
        );
    }

    #[test]
    fn detects_bit_flip_deleted_line_truncation_midfile_header_and_anchor_issues() {
        let dir = TempDir::new().expect("tempdir");
        let log = AuditLog::open(dir.path()).expect("open");
        for i in 0..4 {
            log.append(
                "sess-2",
                AuditEventKind::ToolDecision {
                    tool: "edit".to_string(),
                    decision: "allow".to_string(),
                    reason: format!("ok {i}"),
                },
            )
            .expect("append");
        }
        log.sync().expect("sync");
        drop(log);

        let active = dir.path().join("audit.jsonl");
        let original = fs::read_to_string(&active).expect("read");

        // 1. Flip a byte in record 1.
        let modified = original.replacen("ok 1", "ok X", 1);
        fs::write(&active, &modified).expect("write");
        assert!(!verify_audit_dir(dir.path()).expect("verify").valid);

        // 2. Delete a middle line.
        let lines: Vec<&str> = original.lines().collect();
        let deleted = format!("{}\n{}\n{}\n", lines[0], lines[2], lines[3]);
        fs::write(&active, &deleted).expect("write");
        assert!(!verify_audit_dir(dir.path()).expect("verify").valid);

        // 3. Truncate trailing newline/partial line.
        let truncated = &original[..original.len() - 5];
        fs::write(&active, truncated).expect("write");
        assert!(!verify_audit_dir(dir.path()).expect("verify").valid);

        // 4. Inject fake `header: false` line.
        let injected_false =
            format!("{original}{{\"header\":false,\"carry_hash\":\"x\",\"next_seq\":0}}\n");
        fs::write(&active, injected_false).expect("write");
        assert!(!verify_audit_dir(dir.path()).expect("verify").valid);

        // 5. Inject mid-file `header: true` line.
        let injected_mid = format!(
            "{original}{{\"header\":true,\"carry_hash\":\"{GENESIS_HASH}\",\"next_seq\":0}}\n"
        );
        fs::write(&active, injected_mid).expect("write");
        assert!(!verify_audit_dir(dir.path()).expect("verify").valid);

        // 6. Corrupt anchor with valid active file -> valid: false.
        fs::write(&active, &original).expect("restore");
        let anchor_path = dir.path().join("audit.anchor.json");
        fs::write(&anchor_path, "{corrupt json").expect("corrupt anchor");
        assert!(!verify_audit_dir(dir.path()).expect("verify").valid);

        // 7. Missing all audit files with existing anchor -> valid: false.
        fs::remove_file(&active).expect("rm active");
        let report_missing = verify_audit_dir(dir.path()).expect("verify missing");
        assert!(!report_missing.valid);
    }

    #[test]
    fn read_audit_records_filters_by_since_unix_secs() {
        let dir = TempDir::new().expect("tempdir");
        let log = AuditLog::open(dir.path()).expect("open");
        let r = log
            .append(
                "sess-ts",
                AuditEventKind::Approval {
                    who: "user sk-secret1234567890abcdef".to_string(),
                    what: "cmd".to_string(),
                    rule: "allow".to_string(),
                },
            )
            .expect("append");
        log.sync().expect("sync");
        assert!(matches!(
            r.event,
            AuditEventKind::Approval { ref who, .. } if who.contains("[REDACTED]")
        ));

        let all = read_audit_records(dir.path(), Some(r.timestamp_secs)).expect("read all");
        assert_eq!(all.len(), 1);
        let future = read_audit_records(dir.path(), Some(r.timestamp_secs.saturating_add(10)))
            .expect("none");
        assert!(future.is_empty());
    }
}
