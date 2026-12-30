//! Hash-chained, append-only JSONL audit log with size-capped rotation and verification.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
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
/// Genesis `prev_hash` for the first audit log file.
pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";
/// Fsync every N appended records.
const FSYNC_EVERY_N: u64 = 8;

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
    /// Optional session ID.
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
        let (prev_hash, next_seq, current_bytes) = if active_path.exists() {
            read_tail_state(&active_path)?
        } else {
            (GENESIS_HASH.to_string(), 0, 0)
        };

        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&active_path)
            .map_err(|e| AuditError::Io {
                path: active_path.clone(),
                source: e,
            })?;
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
    pub fn append(
        &self,
        session_id: &str,
        event: AuditEventKind,
    ) -> Result<AuditRecord, AuditError> {
        let mut guard = self.inner.lock().map_err(|_| AuditError::Codec {
            message: "audit log mutex poisoned".to_string(),
        })?;

        let redacted_event = redact_event(event);
        let timestamp_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        if guard.current_bytes >= guard.max_bytes {
            rotate_active_file(&mut guard)?;
        }

        let seq = guard.next_seq;
        let prev_hash = guard.prev_hash.clone();
        let hash =
            compute_record_hash(&prev_hash, seq, timestamp_secs, session_id, &redacted_event)?;

        let record = AuditRecord {
            seq,
            timestamp_secs,
            session_id: session_id.to_string(),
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

        guard.current_bytes += line.len() as u64;
        guard.prev_hash = hash;
        guard.next_seq += 1;
        guard.writes_since_fsync += 1;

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
        let f = File::open(&path).map_err(|e| AuditError::Io {
            path: path.clone(),
            source: e,
        })?;
        let reader = BufReader::new(f);
        for line in reader.lines() {
            let line = line.map_err(|e| AuditError::Io {
                path: path.clone(),
                source: e,
            })?;
            if line.trim().is_empty() {
                continue;
            }
            if serde_json::from_str::<AuditHeader>(&line).is_ok_and(|h| h.header) {
                continue;
            }
            let rec: AuditRecord = serde_json::from_str(&line).map_err(|e| AuditError::Codec {
                message: format!("corrupt record in '{}': {e}", path.display()),
            })?;
            if since_unix_secs.is_none_or(|s| rec.timestamp_secs >= s) {
                out.push(rec);
            }
        }
    }
    Ok(out)
}

/// Verify hash-chain integrity across all audit files in `dir`.
pub fn verify_audit_dir(dir: &Path) -> Result<AuditVerifyReport, AuditError> {
    let files = collect_audit_files(dir)?;
    if files.is_empty() {
        return Ok(AuditVerifyReport {
            records_verified: 0,
            files_checked: 0,
            valid: true,
            error: None,
        });
    }

    let anchor_path = dir.join("audit.anchor.json");
    let (mut expected_prev, mut expected_seq) = if anchor_path.exists() {
        let raw_anchor = fs::read_to_string(&anchor_path).map_err(|e| AuditError::Io {
            path: anchor_path.clone(),
            source: e,
        })?;
        let anchor: AuditAnchor =
            serde_json::from_str(&raw_anchor).map_err(|e| AuditError::Codec {
                message: format!("corrupt audit anchor '{}': {e}", anchor_path.display()),
            })?;
        (anchor.carry_hash, anchor.next_seq)
    } else {
        (GENESIS_HASH.to_string(), 0u64)
    };
    let mut records_verified = 0u64;

    for path in &files {
        let raw = fs::read_to_string(path).map_err(|e| AuditError::Io {
            path: path.clone(),
            source: e,
        })?;
        if !raw.is_empty() && !raw.ends_with('\n') {
            return Ok(AuditVerifyReport {
                records_verified,
                files_checked: files.len(),
                valid: false,
                error: Some(format!("truncated trailing line in '{}'", path.display())),
            });
        }

        for (line_no, line) in raw.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(hdr) = serde_json::from_str::<AuditHeader>(line) {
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
                continue;
            }

            let rec: AuditRecord = match serde_json::from_str(line) {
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

            expected_prev = rec.hash;
            expected_seq += 1;
            records_verified += 1;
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

    // Find next rotation index (width-6 prevents lexicographical misordering past 9999).
    let mut idx = 1u64;
    loop {
        let candidate = state.dir.join(format!("audit.{idx:06}.jsonl"));
        if !candidate.exists() {
            fs::rename(&state.active_path, &candidate).map_err(|e| AuditError::Io {
                path: state.active_path.clone(),
                source: e,
            })?;
            break;
        }
        idx += 1;
    }

    // Cap total retained rotated files so audit logs cannot grow unboundedly on disk.
    // When pruning the oldest rotated file, advance `audit.anchor.json` from the next
    // retained file's carry header (or its tail) so legitimate pruning stays verifiable.
    let mut rotated = collect_rotated_only(&state.dir)?;
    while rotated.len() > MAX_ROTATED_AUDIT_FILES {
        let oldest = rotated.remove(0);
        if let Ok((carry_hash, next_seq, _)) = read_tail_state(&oldest) {
            let anchor = AuditAnchor {
                carry_hash,
                next_seq,
            };
            if let Ok(json) = serde_json::to_string(&anchor) {
                let anchor_path = state.dir.join("audit.anchor.json");
                let _ = fs::write(&anchor_path, json);
                restrict_file_mode_0600(&anchor_path);
            }
        }
        let _ = fs::remove_file(oldest);
    }

    let mut new_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&state.active_path)
        .map_err(|e| AuditError::Io {
            path: state.active_path.clone(),
            source: e,
        })?;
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

    state.file = new_file;
    state.current_bytes = hline.len() as u64;
    Ok(())
}

fn read_tail_state(path: &Path) -> Result<(String, u64, u64), AuditError> {
    let meta = fs::metadata(path).map_err(|e| AuditError::Io {
        path: path.to_path_buf(),
        source: e,
    })?;
    let f = File::open(path).map_err(|e| AuditError::Io {
        path: path.to_path_buf(),
        source: e,
    })?;
    let reader = BufReader::new(f);
    let mut prev_hash = GENESIS_HASH.to_string();
    let mut next_seq = 0u64;

    for line in reader.lines() {
        let line = line.map_err(|e| AuditError::Io {
            path: path.to_path_buf(),
            source: e,
        })?;
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(hdr) = serde_json::from_str::<AuditHeader>(&line) {
            if hdr.header {
                prev_hash = hdr.carry_hash;
                next_seq = hdr.next_seq;
            }
            continue;
        }
        let rec: AuditRecord = serde_json::from_str(&line).map_err(|e| AuditError::Codec {
            message: format!("corrupt audit record in '{}': {e}", path.display()),
        })?;
        prev_hash = rec.hash;
        next_seq = rec.seq + 1;
    }

    Ok((prev_hash, next_seq, meta.len()))
}

fn collect_rotated_only(dir: &Path) -> Result<Vec<PathBuf>, AuditError> {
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
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("audit.") && name.ends_with(".jsonl") && name != "audit.jsonl" {
            rotated.push(entry.path());
        }
    }
    rotated.sort();
    Ok(rotated)
}

fn collect_audit_files(dir: &Path) -> Result<Vec<PathBuf>, AuditError> {
    let mut rotated = collect_rotated_only(dir)?;
    let active = dir.join("audit.jsonl");
    if active.exists() {
        rotated.push(active);
    }
    Ok(rotated)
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
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    Ok(out)
}

fn redact_event(event: AuditEventKind) -> AuditEventKind {
    match event {
        AuditEventKind::ToolRequest { tool, args_summary } => AuditEventKind::ToolRequest {
            tool,
            args_summary: redact_secrets(&args_summary),
        },
        AuditEventKind::ToolDecision {
            tool,
            decision,
            reason,
        } => AuditEventKind::ToolDecision {
            tool,
            decision,
            reason: redact_secrets(&reason),
        },
        AuditEventKind::ToolResult { tool, ok, summary } => AuditEventKind::ToolResult {
            tool,
            ok,
            summary: redact_secrets(&summary),
        },
        AuditEventKind::Approval { who, what, rule } => AuditEventKind::Approval {
            who,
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
                "sess-1",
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
            if let AuditEventKind::ToolRequest { args_summary, .. } = &r.event {
                assert!(!args_summary.contains("sk-secret"));
                assert!(args_summary.contains("[REDACTED]"));
            }
        }
    }

    #[test]
    fn detects_bit_flip_deleted_line_and_truncation() {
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
        let r1 = verify_audit_dir(dir.path()).expect("verify");
        assert!(!r1.valid);

        // 2. Delete a middle line.
        let lines: Vec<&str> = original.lines().collect();
        let deleted = format!("{}\n{}\n{}\n", lines[0], lines[2], lines[3]);
        fs::write(&active, &deleted).expect("write");
        let r2 = verify_audit_dir(dir.path()).expect("verify");
        assert!(!r2.valid);

        // 3. Truncate trailing newline/partial line.
        let truncated = &original[..original.len() - 5];
        fs::write(&active, truncated).expect("write");
        let r3 = verify_audit_dir(dir.path()).expect("verify");
        assert!(!r3.valid);

        // 4. Inject fake `header: false` line -> must fail verification.
        let injected =
            format!("{original}{{\"header\":false,\"carry_hash\":\"x\",\"next_seq\":0}}\n");
        fs::write(&active, injected).expect("write");
        let r4 = verify_audit_dir(dir.path()).expect("verify");
        assert!(!r4.valid);
    }
}
