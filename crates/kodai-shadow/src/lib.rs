//! Checkpoints and shadow workspace management.
//!
//! M01 provides git-CLI checkpoints (`refs/kodai/checkpoints/<id>`) and a
//! content-addressed fallback snapshot store under `.kodai/snapshots/` when
//! git is unavailable.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Monotonic counter preventing checkpoint ID collisions within the same second/PID.
static CHECKPOINT_SEQ: AtomicU64 = AtomicU64::new(0);

/// Directories excluded from both checkpoint capture and cleanup so user dependencies
/// and build caches are never copied or wiped during `kodai undo`.
const EXCLUDED_DIRS: &[&str] = &[
    ".git",
    ".kodai",
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
];

/// Maximum single file size captured by the non-git fallback snapshot store (16 MiB).
const MAX_SNAPSHOT_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum total bytes captured by the non-git fallback snapshot store (128 MiB).
const MAX_SNAPSHOT_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
/// Maximum manifest JSON size accepted on restore (64 MiB).
const MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum checkpoint ID length in bytes.
const MAX_CHECKPOINT_ID_LEN: usize = 128;
/// Required prefix for git-backed checkpoint refs.
const GIT_REF_PREFIX: &str = "refs/kodai/checkpoints/";
/// Stream buffer size for blob verification and copying (64 KiB).
const STREAM_BUF_BYTES: usize = 64 * 1024;
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// Errors returned by checkpoint creation or restoration.
#[derive(Debug, Error)]
pub enum CheckpointError {
    /// Failed to execute `git`.
    #[error(
        "Git checkpoint command failed: {message}\n\
         Try: verify `git` is installed and the repository is healthy."
    )]
    Git {
        /// Error detail.
        message: String,
    },

    /// Filesystem snapshot error.
    #[error("Snapshot storage error: {message}")]
    Io {
        /// Error detail.
        message: String,
    },

    /// Requested checkpoint ID was not found.
    #[error("Checkpoint '{id}' not found.")]
    NotFound {
        /// Checkpoint identifier.
        id: String,
    },
}

/// Metadata for a saved checkpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointRecord {
    /// Unique checkpoint ID.
    pub id: String,
    /// Unix timestamp in seconds.
    pub created_at: u64,
    /// Optional git ref (`refs/kodai/checkpoints/<id>`) when git-backed.
    pub git_ref: Option<String>,
    /// Human note.
    pub note: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct SnapshotManifest {
    pub record: CheckpointRecord,
    /// Relative path -> hex SHA-256 of original content (`None` if file did not exist).
    pub files: BTreeMap<String, Option<String>>,
    /// Relative paths skipped due to snapshot size limits; never deleted on restore.
    #[serde(default)]
    pub skipped: BTreeSet<String>,
}

/// RAII guard removing temporary files (such as temporary git index files) on drop.
struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Manages checkpoints and `kodai undo` for a workspace.
#[derive(Debug, Clone)]
pub struct CheckpointManager {
    workspace: PathBuf,
    kodai_dir: PathBuf,
}

impl CheckpointManager {
    /// Create a [`CheckpointManager`] for `workspace`.
    #[must_use]
    pub fn new(workspace: PathBuf) -> Self {
        let kodai_dir = workspace.join(".kodai");
        Self {
            workspace,
            kodai_dir,
        }
    }

    /// Return true if `workspace` is inside a git work tree and `git` CLI is available.
    #[must_use]
    pub fn is_git_repo(&self) -> bool {
        Command::new("git")
            .args(["rev-parse", "--is-inside-work-tree"])
            .current_dir(&self.workspace)
            .output()
            .is_ok_and(|o| {
                o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true"
            })
    }

    /// Create a checkpoint capturing the current working tree (including untracked files).
    pub fn create(&self, note: &str) -> Result<CheckpointRecord, CheckpointError> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let seq = CHECKPOINT_SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("cp-{now}-{}-{seq}", std::process::id());

        if self.is_git_repo() {
            self.create_git_checkpoint(&id, now, note)
        } else {
            self.create_snapshot_checkpoint(&id, now, note)
        }
    }

    /// Return the set of relative paths skipped by snapshot size limits for `id`.
    pub fn skipped_files(&self, id: &str) -> Result<BTreeSet<String>, CheckpointError> {
        validate_checkpoint_id(id)?;
        let manifest_path = self
            .snapshots_dir()
            .join("manifests")
            .join(format!("{id}.json"));
        let manifest = self.read_manifest(&manifest_path, id)?;
        Ok(manifest.skipped)
    }

    /// List all saved checkpoints, newest first.
    pub fn list(&self) -> Result<Vec<CheckpointRecord>, CheckpointError> {
        let dir = self.checkpoints_meta_dir();
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut records = Vec::new();
        let entries = fs::read_dir(&dir).map_err(|e| CheckpointError::Io {
            message: e.to_string(),
        })?;
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("json") {
                if let Ok(meta) = fs::symlink_metadata(&p) {
                    if !meta.file_type().is_file() || is_reparse_point(&meta) {
                        continue;
                    }
                } else {
                    continue;
                }
                if let Ok(raw) = read_file_capped(&p, MAX_MANIFEST_BYTES) {
                    if let Ok(rec) = serde_json::from_slice::<CheckpointRecord>(&raw) {
                        if is_valid_checkpoint_id(&rec.id) {
                            records.push(rec);
                        }
                    }
                }
            }
        }
        records.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        Ok(records)
    }

    /// Restore the workspace to `id` (or the latest checkpoint if `id` is `None`).
    pub fn restore(&self, id: Option<&str>) -> Result<CheckpointRecord, CheckpointError> {
        if let Some(wanted) = id {
            validate_checkpoint_id(wanted)?;
        }
        let records = self.list()?;
        let target = match id {
            Some(wanted) => records
                .into_iter()
                .find(|r| r.id == wanted)
                .ok_or_else(|| CheckpointError::NotFound {
                    id: wanted.to_string(),
                })?,
            None => records
                .into_iter()
                .next()
                .ok_or_else(|| CheckpointError::NotFound {
                    id: "latest".to_string(),
                })?,
        };

        validate_checkpoint_id(&target.id)?;
        if let Some(git_ref) = &target.git_ref {
            validate_git_ref(git_ref)?;
            self.restore_git_checkpoint(git_ref)?;
        } else {
            self.restore_snapshot_checkpoint(&target.id)?;
        }
        Ok(target)
    }

    fn checkpoints_meta_dir(&self) -> PathBuf {
        self.kodai_dir.join("checkpoints")
    }

    fn snapshots_dir(&self) -> PathBuf {
        self.kodai_dir.join("snapshots")
    }

    fn save_record(&self, record: &CheckpointRecord) -> Result<(), CheckpointError> {
        validate_checkpoint_id(&record.id)?;
        let dir = self.checkpoints_meta_dir();
        fs::create_dir_all(&dir).map_err(|e| CheckpointError::Io {
            message: e.to_string(),
        })?;
        let path = dir.join(format!("{}.json", record.id));
        let json = serde_json::to_vec_pretty(record).map_err(|e| CheckpointError::Io {
            message: e.to_string(),
        })?;
        write_atomic_private(&path, &json)
    }

    fn create_git_checkpoint(
        &self,
        id: &str,
        created_at: u64,
        note: &str,
    ) -> Result<CheckpointRecord, CheckpointError> {
        validate_checkpoint_id(id)?;
        // Use a temporary git index so the user's real index and HEAD are untouched.
        fs::create_dir_all(&self.kodai_dir).map_err(|e| CheckpointError::Io {
            message: e.to_string(),
        })?;
        let tmp_index = self.kodai_dir.join(format!("tmp-index-{id}"));
        let _ = fs::remove_file(&tmp_index);
        let _guard = TempFileGuard(tmp_index.clone());

        let add_out = Command::new("git")
            .args([
                "-c",
                "core.autocrlf=false",
                "add",
                "-A",
                "--",
                ".",
                ":(exclude).kodai",
            ])
            .env("GIT_INDEX_FILE", &tmp_index)
            .current_dir(&self.workspace)
            .output()
            .map_err(|e| CheckpointError::Git {
                message: e.to_string(),
            })?;
        if !add_out.status.success() {
            return Err(CheckpointError::Git {
                message: String::from_utf8_lossy(&add_out.stderr).to_string(),
            });
        }

        let tree_out = Command::new("git")
            .args(["write-tree"])
            .env("GIT_INDEX_FILE", &tmp_index)
            .current_dir(&self.workspace)
            .output()
            .map_err(|e| CheckpointError::Git {
                message: e.to_string(),
            })?;
        if !tree_out.status.success() {
            return Err(CheckpointError::Git {
                message: String::from_utf8_lossy(&tree_out.stderr).to_string(),
            });
        }
        let tree_sha = String::from_utf8_lossy(&tree_out.stdout).trim().to_string();

        let commit_out = Command::new("git")
            .args([
                "-c",
                "core.autocrlf=false",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "user.name=Kodai",
                "-c",
                "user.email=kodai@local",
                "commit-tree",
                &tree_sha,
                "-m",
                note,
            ])
            .current_dir(&self.workspace)
            .output()
            .map_err(|e| CheckpointError::Git {
                message: e.to_string(),
            })?;
        if !commit_out.status.success() {
            return Err(CheckpointError::Git {
                message: String::from_utf8_lossy(&commit_out.stderr).to_string(),
            });
        }
        let commit_sha = String::from_utf8_lossy(&commit_out.stdout)
            .trim()
            .to_string();

        let git_ref = format!("{GIT_REF_PREFIX}{id}");
        validate_git_ref(&git_ref)?;
        // `git update-ref` does not take `--` before `<refname>`; `--no-deref` avoids
        // following symbolic refs and `git_ref` is strictly validated above.
        let ref_out = Command::new("git")
            .args(["update-ref", "--no-deref", &git_ref, &commit_sha])
            .current_dir(&self.workspace)
            .output()
            .map_err(|e| CheckpointError::Git {
                message: e.to_string(),
            })?;
        if !ref_out.status.success() {
            return Err(CheckpointError::Git {
                message: String::from_utf8_lossy(&ref_out.stderr).to_string(),
            });
        }

        let record = CheckpointRecord {
            id: id.to_string(),
            created_at,
            git_ref: Some(git_ref),
            note: note.to_string(),
        };
        self.save_record(&record)?;
        Ok(record)
    }

    fn restore_git_checkpoint(&self, git_ref: &str) -> Result<(), CheckpointError> {
        validate_git_ref(git_ref)?;
        // Read checkpoint tree into a unique temporary index, validate all paths
        // before removing any file, then remove non-checkpoint tracked/untracked
        // files and checkout the checkpoint tree.
        fs::create_dir_all(&self.kodai_dir).map_err(|e| CheckpointError::Io {
            message: e.to_string(),
        })?;
        let seq = CHECKPOINT_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_index = self
            .kodai_dir
            .join(format!("tmp-restore-index-{}-{seq}", std::process::id()));
        let _ = fs::remove_file(&tmp_index);
        let _guard = TempFileGuard(tmp_index.clone());

        let read_out = Command::new("git")
            .args(["read-tree", git_ref])
            .env("GIT_INDEX_FILE", &tmp_index)
            .current_dir(&self.workspace)
            .output()
            .map_err(|e| CheckpointError::Git {
                message: e.to_string(),
            })?;
        if !read_out.status.success() {
            return Err(CheckpointError::Git {
                message: String::from_utf8_lossy(&read_out.stderr).to_string(),
            });
        }

        // Query checkpoint entries; abort immediately on failure or unsafe paths
        // before deleting any working-tree files.
        let ls_tree = Command::new("git")
            .args(["ls-tree", "-r", "--name-only", "-z", git_ref, "--"])
            .current_dir(&self.workspace)
            .output()
            .map_err(|e| CheckpointError::Git {
                message: e.to_string(),
            })?;
        if !ls_tree.status.success() {
            return Err(CheckpointError::Git {
                message: format!(
                    "git ls-tree failed: {}",
                    String::from_utf8_lossy(&ls_tree.stderr)
                ),
            });
        }
        let mut keep_set: HashSet<String> = HashSet::new();
        for rel in String::from_utf8_lossy(&ls_tree.stdout)
            .split('\0')
            .filter(|s| !s.is_empty())
        {
            if is_excluded_rel_path(rel) {
                continue;
            }
            if !is_safe_rel_path(rel) {
                return Err(CheckpointError::Git {
                    message: format!("refusing unsafe path in checkpoint tree: '{rel}'"),
                });
            }
            ensure_no_symlink_parent(&self.workspace, rel)?;
            keep_set.insert(rel.to_string());
        }

        // Query ONLY non-ignored files (`--cached --others --exclude-standard`) so `.env`,
        // `node_modules/`, `.venv/`, build caches, and user-ignored files are NEVER deleted.
        let ls_curr_out = Command::new("git")
            .args([
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ])
            .current_dir(&self.workspace)
            .output()
            .map_err(|e| CheckpointError::Git {
                message: e.to_string(),
            })?;
        if !ls_curr_out.status.success() {
            return Err(CheckpointError::Git {
                message: format!(
                    "git ls-files failed: {}",
                    String::from_utf8_lossy(&ls_curr_out.stderr)
                ),
            });
        }

        let mut to_remove = Vec::new();
        for rel in String::from_utf8_lossy(&ls_curr_out.stdout)
            .split('\0')
            .filter(|s| !s.is_empty())
        {
            if is_excluded_rel_path(rel) || !is_safe_rel_path(rel) {
                continue;
            }
            ensure_no_symlink_parent(&self.workspace, rel)?;
            if !keep_set.contains(rel) {
                to_remove.push(rel.to_string());
            }
        }

        for rel in to_remove {
            ensure_no_symlink_parent(&self.workspace, &rel)?;
            let target = self.workspace.join(&rel);
            if let Ok(meta) = fs::symlink_metadata(&target) {
                if meta.file_type().is_file() && !is_reparse_point(&meta) {
                    let _ = fs::remove_file(&target);
                }
            }
        }

        let co_out = Command::new("git")
            .args(["-c", "core.autocrlf=false", "checkout-index", "-a", "-f"])
            .env("GIT_INDEX_FILE", &tmp_index)
            .current_dir(&self.workspace)
            .output()
            .map_err(|e| CheckpointError::Git {
                message: e.to_string(),
            })?;
        if !co_out.status.success() {
            return Err(CheckpointError::Git {
                message: String::from_utf8_lossy(&co_out.stderr).to_string(),
            });
        }
        Ok(())
    }

    fn create_snapshot_checkpoint(
        &self,
        id: &str,
        created_at: u64,
        note: &str,
    ) -> Result<CheckpointRecord, CheckpointError> {
        self.create_snapshot_checkpoint_with_limits(
            id,
            created_at,
            note,
            MAX_SNAPSHOT_FILE_BYTES,
            MAX_SNAPSHOT_TOTAL_BYTES,
        )
    }

    fn create_snapshot_checkpoint_with_limits(
        &self,
        id: &str,
        created_at: u64,
        note: &str,
        max_file_bytes: u64,
        max_total_bytes: u64,
    ) -> Result<CheckpointRecord, CheckpointError> {
        validate_checkpoint_id(id)?;
        let blobs_dir = self.snapshots_dir().join("blobs");
        let manifests_dir = self.snapshots_dir().join("manifests");
        fs::create_dir_all(&blobs_dir).map_err(|e| CheckpointError::Io {
            message: e.to_string(),
        })?;
        fs::create_dir_all(&manifests_dir).map_err(|e| CheckpointError::Io {
            message: e.to_string(),
        })?;

        let rel_files = collect_workspace_files(&self.workspace, &self.workspace)?;
        let mut files = BTreeMap::new();
        let mut skipped = BTreeSet::new();
        let mut captured_bytes = 0_u64;
        for rel in rel_files {
            if is_excluded_rel_path(&rel) || is_secret_like_rel(&rel) {
                continue;
            }
            if !is_safe_rel_path(&rel) {
                skipped.insert(rel);
                continue;
            }
            let abs = self.workspace.join(&rel);
            let Ok(meta) = fs::symlink_metadata(&abs) else {
                continue;
            };
            if meta.file_type().is_symlink()
                || is_reparse_point(&meta)
                || !meta.file_type().is_file()
            {
                continue;
            }
            let Ok(file) = File::open(&abs) else {
                continue;
            };
            let cap = max_file_bytes.saturating_add(1);
            let mut data = Vec::new();
            file.take(cap)
                .read_to_end(&mut data)
                .map_err(|e| CheckpointError::Io {
                    message: e.to_string(),
                })?;
            let size = data.len() as u64;
            if size > max_file_bytes || captured_bytes.saturating_add(size) > max_total_bytes {
                skipped.insert(rel);
                continue;
            }
            captured_bytes = captured_bytes.saturating_add(size);
            let hash = sha256_hex(&data);
            let blob_path = blobs_dir.join(&hash);
            if !blob_path.exists() {
                write_atomic_private(&blob_path, &data)?;
            }
            files.insert(rel, Some(hash));
        }

        let record = CheckpointRecord {
            id: id.to_string(),
            created_at,
            git_ref: None,
            note: note.to_string(),
        };
        let manifest = SnapshotManifest {
            record: record.clone(),
            files,
            skipped,
        };
        let manifest_json =
            serde_json::to_vec_pretty(&manifest).map_err(|e| CheckpointError::Io {
                message: e.to_string(),
            })?;
        write_atomic_private(&manifests_dir.join(format!("{id}.json")), &manifest_json)?;
        self.save_record(&record)?;
        Ok(record)
    }

    fn read_manifest(
        &self,
        manifest_path: &Path,
        id: &str,
    ) -> Result<SnapshotManifest, CheckpointError> {
        let meta = fs::symlink_metadata(manifest_path)
            .map_err(|_| CheckpointError::NotFound { id: id.to_string() })?;
        if !meta.file_type().is_file() || is_reparse_point(&meta) {
            return Err(CheckpointError::Io {
                message: format!("refusing non-regular manifest file for checkpoint '{id}'"),
            });
        }
        let raw = read_file_capped(manifest_path, MAX_MANIFEST_BYTES)
            .map_err(|_| CheckpointError::NotFound { id: id.to_string() })?;
        let manifest: SnapshotManifest =
            serde_json::from_slice(&raw).map_err(|e| CheckpointError::Io {
                message: e.to_string(),
            })?;
        if manifest.record.id != id {
            return Err(CheckpointError::Io {
                message: format!(
                    "manifest id mismatch: expected '{id}', found '{}'",
                    manifest.record.id
                ),
            });
        }
        Ok(manifest)
    }

    fn restore_snapshot_checkpoint(&self, id: &str) -> Result<(), CheckpointError> {
        validate_checkpoint_id(id)?;
        let manifest_path = self
            .snapshots_dir()
            .join("manifests")
            .join(format!("{id}.json"));
        let manifest = self.read_manifest(&manifest_path, id)?;
        let blobs_dir = self.snapshots_dir().join("blobs");

        // Guard `.kodai/snapshots/blobs` against symlinks.
        if !blobs_dir.exists() && manifest.files.values().any(Option::is_some) {
            return Err(CheckpointError::Io {
                message: "snapshot blobs directory is missing".to_string(),
            });
        }
        ensure_no_symlink_parent(&self.workspace, ".kodai/snapshots/blobs")?;

        // Phase 1: validate EVERY manifest path, skipped path, parent directory, and
        // blob SHA-256 hash BEFORE deleting or overwriting a single user file.
        for rel in &manifest.skipped {
            if !is_safe_rel_path(rel) {
                return Err(CheckpointError::Io {
                    message: format!("refusing unsafe skipped path in snapshot manifest: '{rel}'"),
                });
            }
            if manifest.files.contains_key(rel) {
                return Err(CheckpointError::Io {
                    message: format!(
                        "snapshot manifest lists '{rel}' in both `files` and `skipped`"
                    ),
                });
            }
        }

        for (rel, maybe_hash) in &manifest.files {
            if !is_safe_rel_path(rel) || is_excluded_rel_path(rel) || is_secret_like_rel(rel) {
                return Err(CheckpointError::Io {
                    message: format!("refusing unsafe path in snapshot manifest: '{rel}'"),
                });
            }
            ensure_no_symlink_parent(&self.workspace, rel)?;
            let target = self.workspace.join(rel);
            if let Ok(meta) = fs::symlink_metadata(&target) {
                if meta.file_type().is_symlink() || is_reparse_point(&meta) {
                    return Err(CheckpointError::Io {
                        message: format!("refusing to restore over symlink target '{rel}'"),
                    });
                }
            }
            if let Some(hash) = maybe_hash {
                if !is_valid_sha256_hex(hash) {
                    return Err(CheckpointError::Io {
                        message: format!("invalid blob hash in snapshot manifest for '{rel}'"),
                    });
                }
                let blob_path = blobs_dir.join(hash);
                verify_blob_file(&blob_path, hash, MAX_SNAPSHOT_FILE_BYTES)?;
            }
        }

        // Phase 2: remove workspace files that were neither captured nor skipped.
        let curr_files = collect_workspace_files(&self.workspace, &self.workspace)?;
        for rel in curr_files {
            if is_excluded_rel_path(&rel)
                || is_secret_like_rel(&rel)
                || manifest.skipped.contains(&rel)
            {
                continue;
            }
            if !manifest.files.contains_key(&rel) {
                ensure_no_symlink_parent(&self.workspace, &rel)?;
                let target = self.workspace.join(&rel);
                if let Ok(meta) = fs::symlink_metadata(&target) {
                    if meta.file_type().is_file() && !is_reparse_point(&meta) {
                        let _ = fs::remove_file(&target);
                    }
                }
            }
        }

        // Phase 3: restore blobs atomically (streaming with SHA-256 re-check).
        for (rel, maybe_hash) in manifest.files {
            ensure_no_symlink_parent(&self.workspace, &rel)?;
            let abs = self.workspace.join(&rel);
            match maybe_hash {
                Some(hash) => {
                    let blob_path = blobs_dir.join(&hash);
                    restore_blob_atomically(&blob_path, &abs, &hash, MAX_SNAPSHOT_FILE_BYTES)?;
                }
                None => {
                    if let Ok(meta) = fs::symlink_metadata(&abs) {
                        if meta.file_type().is_file() && !is_reparse_point(&meta) {
                            let _ = fs::remove_file(&abs);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

fn verify_blob_file(
    path: &Path,
    expected_hash: &str,
    max_bytes: u64,
) -> Result<(), CheckpointError> {
    let meta = fs::symlink_metadata(path).map_err(|e| CheckpointError::Io {
        message: format!("missing snapshot blob '{}': {e}", path.display()),
    })?;
    if !meta.file_type().is_file() || is_reparse_point(&meta) {
        return Err(CheckpointError::Io {
            message: format!("snapshot blob '{}' is not a regular file", path.display()),
        });
    }
    let file = File::open(path).map_err(|e| CheckpointError::Io {
        message: format!("cannot open snapshot blob '{}': {e}", path.display()),
    })?;
    let mut reader = file.take(max_bytes.saturating_add(1));
    let mut hasher = Sha256::new();
    let mut buf = [0u8; STREAM_BUF_BYTES];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| CheckpointError::Io {
            message: format!("failed reading snapshot blob '{}': {e}", path.display()),
        })?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Err(CheckpointError::Io {
                message: format!("snapshot blob '{}' exceeds max size", path.display()),
            });
        }
        hasher.update(&buf[..n]);
    }
    let actual = digest_to_hex(&hasher.finalize());
    if !actual.eq_ignore_ascii_case(expected_hash) {
        return Err(CheckpointError::Io {
            message: format!(
                "snapshot blob hash mismatch for '{}': expected {expected_hash}, got {actual}",
                path.display()
            ),
        });
    }
    Ok(())
}

fn restore_blob_atomically(
    blob_path: &Path,
    dest: &Path,
    expected_hash: &str,
    max_bytes: u64,
) -> Result<(), CheckpointError> {
    let meta = fs::symlink_metadata(blob_path).map_err(|e| CheckpointError::Io {
        message: format!("missing snapshot blob '{}': {e}", blob_path.display()),
    })?;
    if !meta.file_type().is_file() || is_reparse_point(&meta) {
        return Err(CheckpointError::Io {
            message: format!(
                "snapshot blob '{}' is not a regular file",
                blob_path.display()
            ),
        });
    }
    if let Ok(dest_meta) = fs::symlink_metadata(dest) {
        if dest_meta.file_type().is_symlink() || is_reparse_point(&dest_meta) {
            return Err(CheckpointError::Io {
                message: format!("refusing to overwrite symlink '{}'", dest.display()),
            });
        }
    }
    let parent = dest.parent().ok_or_else(|| CheckpointError::Io {
        message: format!(
            "restore target '{}' has no parent directory",
            dest.display()
        ),
    })?;
    fs::create_dir_all(parent).map_err(|e| CheckpointError::Io {
        message: e.to_string(),
    })?;

    let seq = CHECKPOINT_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "restore".to_string());
    let tmp_path = parent.join(format!(
        ".{file_name}.kodai-tmp-{}-{seq}",
        std::process::id()
    ));
    let _guard = TempFileGuard(tmp_path.clone());

    let mut reader = File::open(blob_path)
        .map_err(|e| CheckpointError::Io {
            message: e.to_string(),
        })?
        .take(max_bytes.saturating_add(1));
    let mut tmp = open_new_temp(&tmp_path, false)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; STREAM_BUF_BYTES];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| CheckpointError::Io {
            message: e.to_string(),
        })?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Err(CheckpointError::Io {
                message: format!("snapshot blob '{}' exceeds max size", blob_path.display()),
            });
        }
        hasher.update(&buf[..n]);
        tmp.write_all(&buf[..n]).map_err(|e| CheckpointError::Io {
            message: e.to_string(),
        })?;
    }
    let actual = digest_to_hex(&hasher.finalize());
    if !actual.eq_ignore_ascii_case(expected_hash) {
        return Err(CheckpointError::Io {
            message: format!(
                "snapshot blob hash mismatch during restore: expected {expected_hash}, got {actual}"
            ),
        });
    }
    tmp.sync_all().map_err(|e| CheckpointError::Io {
        message: e.to_string(),
    })?;
    drop(tmp);
    fs::rename(&tmp_path, dest).map_err(|e| CheckpointError::Io {
        message: e.to_string(),
    })?;
    Ok(())
}

fn write_atomic_private(path: &Path, bytes: &[u8]) -> Result<(), CheckpointError> {
    let parent = path.parent().ok_or_else(|| CheckpointError::Io {
        message: format!("target '{}' has no parent directory", path.display()),
    })?;
    fs::create_dir_all(parent).map_err(|e| CheckpointError::Io {
        message: e.to_string(),
    })?;
    let seq = CHECKPOINT_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "tmp".to_string());
    let tmp_path = parent.join(format!(".{file_name}.tmp-{}-{seq}", std::process::id()));
    let _guard = TempFileGuard(tmp_path.clone());

    let mut tmp = open_new_temp(&tmp_path, true)?;
    tmp.write_all(bytes).map_err(|e| CheckpointError::Io {
        message: e.to_string(),
    })?;
    tmp.sync_all().map_err(|e| CheckpointError::Io {
        message: e.to_string(),
    })?;
    drop(tmp);
    restrict_mode_0600(&tmp_path);
    fs::rename(&tmp_path, path).map_err(|e| CheckpointError::Io {
        message: e.to_string(),
    })?;
    restrict_mode_0600(path);
    Ok(())
}

fn open_new_temp(path: &Path, private: bool) -> Result<File, CheckpointError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = private;
    opts.open(path).map_err(|e| CheckpointError::Io {
        message: e.to_string(),
    })
}

fn restrict_mode_0600(path: &Path) {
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

fn read_file_capped(path: &Path, max_bytes: u64) -> Result<Vec<u8>, CheckpointError> {
    let file = File::open(path).map_err(|e| CheckpointError::Io {
        message: e.to_string(),
    })?;
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| CheckpointError::Io {
            message: e.to_string(),
        })?;
    if buf.len() as u64 > max_bytes {
        return Err(CheckpointError::Io {
            message: format!("file '{}' exceeds maximum allowed size", path.display()),
        });
    }
    Ok(buf)
}

fn sha256_hex(data: &[u8]) -> String {
    digest_to_hex(&Sha256::digest(data))
}

fn digest_to_hex(digest: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut buf = String::with_capacity(digest.len() * 2);
    for &b in digest {
        buf.push(HEX[(b >> 4) as usize] as char);
        buf.push(HEX[(b & 0x0f) as usize] as char);
    }
    buf
}

fn is_valid_checkpoint_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_CHECKPOINT_ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn validate_checkpoint_id(id: &str) -> Result<(), CheckpointError> {
    if !is_valid_checkpoint_id(id) {
        return Err(CheckpointError::Io {
            message: format!("invalid checkpoint id '{id}'"),
        });
    }
    Ok(())
}

fn validate_git_ref(git_ref: &str) -> Result<(), CheckpointError> {
    let Some(suffix) = git_ref.strip_prefix(GIT_REF_PREFIX) else {
        return Err(CheckpointError::Git {
            message: format!("invalid checkpoint git ref '{git_ref}' (wrong prefix)"),
        });
    };
    if suffix.is_empty()
        || suffix.contains("..")
        || suffix.ends_with(".lock")
        || suffix.chars().any(|c| c.is_whitespace() || c.is_control())
        || !is_valid_checkpoint_id(suffix)
    {
        return Err(CheckpointError::Git {
            message: format!("invalid checkpoint git ref '{git_ref}'"),
        });
    }
    Ok(())
}

fn is_excluded_rel_path(rel: &str) -> bool {
    rel.split(['/', '\\'])
        .any(|seg| EXCLUDED_DIRS.contains(&seg))
}

fn is_secret_like_rel(rel: &str) -> bool {
    let name = rel.rsplit(['/', '\\']).next().unwrap_or(rel);
    let lower = name.to_ascii_lowercase();
    lower == ".env"
        || lower.starts_with(".env.")
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || lower.starts_with("id_")
}

fn is_safe_rel_path(rel: &str) -> bool {
    if rel.is_empty() || rel.contains('\0') || rel.contains(':') {
        return false;
    }
    if rel.chars().any(char::is_control) {
        return false;
    }
    for seg in rel.split(['/', '\\']) {
        if seg.is_empty() || seg == "." || seg == ".." {
            return false;
        }
        if seg.ends_with(' ') || seg.ends_with('.') {
            return false;
        }
        if is_windows_reserved_name(seg) {
            return false;
        }
    }
    Path::new(rel)
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .trim_end_matches([' ', '.']);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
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
    )
}

fn ensure_no_symlink_parent(root: &Path, rel: &str) -> Result<(), CheckpointError> {
    let mut cur = root.to_path_buf();
    let segments: Vec<&str> = rel.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
    // Check every parent directory component (all except final file name).
    for seg in segments.iter().take(segments.len().saturating_sub(1)) {
        cur.push(seg);
        if let Ok(meta) = fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() || is_reparse_point(&meta) {
                return Err(CheckpointError::Io {
                    message: format!("refusing symlink parent directory '{}'", cur.display()),
                });
            }
        }
    }
    Ok(())
}

fn is_reparse_point(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn collect_workspace_files(root: &Path, dir: &Path) -> Result<Vec<String>, CheckpointError> {
    let mut out = Vec::new();
    let entries = fs::read_dir(dir).map_err(|e| CheckpointError::Io {
        message: e.to_string(),
    })?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if EXCLUDED_DIRS.contains(&name_str.as_ref()) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || is_reparse_point(&meta) {
            continue;
        }
        if meta.file_type().is_dir() {
            out.extend(collect_workspace_files(root, &path)?);
        } else if meta.file_type().is_file() {
            if let Ok(rel) = path.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn non_git_snapshot_checkpoint_and_undo_restores_deleted_modified_and_untracked() {
        let tmp = TempDir::new().expect("tempdir");
        let a = tmp.path().join("a.txt");
        let bin = tmp.path().join("data.bin");
        fs::write(&a, "original").expect("write a");
        fs::write(&bin, [0_u8, 1, 2, 255]).expect("write bin");

        let mgr = CheckpointManager::new(tmp.path().to_path_buf());
        assert!(!mgr.is_git_repo());
        let cp = mgr.create("before edit").expect("create");

        // Mutate, delete, and add new file
        fs::write(&a, "modified").expect("mod a");
        fs::remove_file(&bin).expect("del bin");
        let extra = tmp.path().join("extra.txt");
        fs::write(&extra, "new").expect("write extra");

        mgr.restore(Some(&cp.id)).expect("restore");
        assert_eq!(fs::read_to_string(&a).expect("read a"), "original");
        assert_eq!(fs::read(&bin).expect("read bin"), vec![0_u8, 1, 2, 255]);
        assert!(!extra.exists());
    }

    #[test]
    fn skipped_large_file_and_secret_files_are_never_deleted_on_undo() {
        let tmp = TempDir::new().expect("tempdir");
        let small = tmp.path().join("small.txt");
        let large = tmp.path().join("large.bin");
        let pem = tmp.path().join("cert.pem");
        let key = tmp.path().join("priv.key");
        let ssh = tmp.path().join("id_ed25519");
        let p12 = tmp.path().join("store.p12");
        let pfx = tmp.path().join("store.pfx");
        fs::write(&small, "ok").expect("write small");
        fs::write(&large, vec![42u8; 2048]).expect("write large");
        fs::write(&pem, "PEM").expect("write pem");
        fs::write(&key, "KEY").expect("write key");
        fs::write(&ssh, "SSH").expect("write ssh");
        fs::write(&p12, "P12").expect("write p12");
        fs::write(&pfx, "PFX").expect("write pfx");

        let mgr = CheckpointManager::new(tmp.path().to_path_buf());
        let cp = mgr
            .create_snapshot_checkpoint_with_limits("cp-limit-test", 1, "limit", 1024, 4096)
            .expect("create");
        let skipped = mgr.skipped_files(&cp.id).expect("skipped");
        assert!(skipped.contains("large.bin"));

        fs::write(&small, "changed").expect("change");
        mgr.restore(Some(&cp.id)).expect("restore");
        assert_eq!(fs::read_to_string(&small).expect("read"), "ok");
        assert_eq!(fs::read(&large).expect("large kept").len(), 2048);
        assert!(pem.exists() && key.exists() && ssh.exists() && p12.exists() && pfx.exists());
    }

    #[test]
    fn rejects_tampered_id_git_ref_and_blob_hash_before_deleting_files() {
        let tmp = TempDir::new().expect("tempdir");
        let a = tmp.path().join("a.txt");
        let keep = tmp.path().join("new.txt");
        fs::write(&a, "original").expect("write a");
        let mgr = CheckpointManager::new(tmp.path().to_path_buf());

        assert!(mgr.restore(Some("../escape")).is_err());
        assert!(validate_git_ref("refs/heads/main").is_err());
        assert!(validate_git_ref("refs/kodai/checkpoints/../main").is_err());
        assert!(validate_git_ref("refs/kodai/checkpoints/bad ref").is_err());
        assert!(validate_git_ref("refs/kodai/checkpoints/cp-1.lock").is_err());
        assert!(validate_git_ref("refs/kodai/checkpoints/cp-1-ok").is_ok());

        let cp = mgr.create("tamper test").expect("create");
        fs::write(&keep, "should survive").expect("write keep");

        // Tamper with stored blob content.
        let manifest_path = tmp
            .path()
            .join(".kodai/snapshots/manifests")
            .join(format!("{}.json", cp.id));
        let manifest: SnapshotManifest =
            serde_json::from_slice(&fs::read(&manifest_path).expect("read m")).expect("parse m");
        let hash = manifest.files["a.txt"].as_ref().expect("hash");
        let blob_path = tmp.path().join(".kodai/snapshots/blobs").join(hash);
        fs::write(&blob_path, "CORRUPTED").expect("tamper blob");

        assert!(mgr.restore(Some(&cp.id)).is_err());
        assert!(
            keep.exists(),
            "restore must fail before deleting any user file on hash mismatch"
        );
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlink_parent_on_snapshot_restore() {
        let tmp = TempDir::new().expect("tempdir");
        let outside = TempDir::new().expect("outside");
        let sub = tmp.path().join("sub");
        fs::create_dir_all(&sub).expect("mkdir");
        fs::write(sub.join("file.txt"), "safe").expect("write");

        let mgr = CheckpointManager::new(tmp.path().to_path_buf());
        let cp = mgr.create("symlink test").expect("create");

        fs::remove_dir_all(&sub).expect("rm sub");
        std::os::unix::fs::symlink(outside.path(), &sub).expect("symlink");

        assert!(mgr.restore(Some(&cp.id)).is_err());
        assert!(!outside.path().join("file.txt").exists());
    }

    #[test]
    fn git_checkpoint_and_undo_preserves_branch_and_restores_dirty_untracked() {
        let tmp = TempDir::new().expect("tempdir");
        let run_git = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(tmp.path())
                .output()
                .expect("git");
            assert!(
                out.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&["init"]);
        run_git(&["config", "user.email", "test@example.com"]);
        run_git(&["config", "user.name", "Test"]);
        run_git(&["config", "core.autocrlf", "false"]);

        let tracked = tmp.path().join("lib.rs");
        fs::write(&tracked, "v1\n").expect("write");
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "init"]);

        // Dirty tracked + untracked before checkpoint
        fs::write(&tracked, "v1-dirty\n").expect("dirty");
        let untracked = tmp.path().join("notes.txt");
        fs::write(&untracked, "keep me").expect("untracked");

        let mgr = CheckpointManager::new(tmp.path().to_path_buf());
        let cp = mgr.create("agent run").expect("checkpoint");

        // Verify `.kodai` was NOT committed into the git checkpoint tree.
        let tree_files = Command::new("git")
            .args([
                "ls-tree",
                "-r",
                "--name-only",
                cp.git_ref.as_deref().expect("ref"),
            ])
            .current_dir(tmp.path())
            .output()
            .expect("ls-tree");
        let tree_str = String::from_utf8_lossy(&tree_files.stdout);
        assert!(
            !tree_str.lines().any(|l| l.starts_with(".kodai")),
            "checkpoint tree must exclude .kodai: {tree_str}"
        );

        // Agent mutates tracked, deletes untracked, creates rogue file
        fs::write(&tracked, "v2-broken\n").expect("mutate");
        fs::remove_file(&untracked).expect("rm untracked");
        let rogue = tmp.path().join("rogue.txt");
        fs::write(&rogue, "oops").expect("rogue");

        mgr.restore(Some(&cp.id)).expect("restore");
        assert_eq!(fs::read_to_string(&tracked).expect("read"), "v1-dirty\n");
        assert_eq!(fs::read_to_string(&untracked).expect("read"), "keep me");
        assert!(!rogue.exists());
    }

    #[test]
    fn git_undo_preserves_gitignored_env_and_node_modules() {
        let tmp = TempDir::new().expect("tempdir");
        let run_git = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(tmp.path())
                .output()
                .expect("git");
            assert!(
                out.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&["init"]);
        run_git(&["config", "user.email", "test@example.com"]);
        run_git(&["config", "user.name", "Test"]);
        run_git(&["config", "core.autocrlf", "false"]);

        fs::write(tmp.path().join(".gitignore"), ".env\nnode_modules/\n").expect("gitignore");
        fs::write(tmp.path().join("src.rs"), "fn v1() {}\n").expect("src");
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "init"]);

        // Create gitignored .env and node_modules/pkg/index.js
        let env_file = tmp.path().join(".env");
        fs::write(&env_file, "SECRET=keep").expect("env");
        fs::create_dir_all(tmp.path().join("node_modules/pkg")).expect("nm");
        let nm_file = tmp.path().join("node_modules/pkg/index.js");
        fs::write(&nm_file, "module.exports = 1;\n").expect("nm file");

        let mgr = CheckpointManager::new(tmp.path().to_path_buf());
        let cp = mgr.create("safe undo").expect("checkpoint");
        fs::write(tmp.path().join("src.rs"), "fn v2() {}\n").expect("mutate");

        mgr.restore(Some(&cp.id)).expect("restore");
        assert_eq!(
            fs::read_to_string(tmp.path().join("src.rs")).expect("r"),
            "fn v1() {}\n"
        );
        assert_eq!(fs::read_to_string(&env_file).expect("env"), "SECRET=keep");
        assert!(nm_file.exists(), "node_modules file must never be wiped");
    }
}
