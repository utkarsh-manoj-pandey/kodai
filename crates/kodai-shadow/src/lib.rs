//! Checkpoints and shadow workspace management.
//!
//! M01 provides git-CLI checkpoints (`refs/kodai/checkpoints/<id>`) and a
//! content-addressed fallback snapshot store under `.kodai/snapshots/` when
//! git is unavailable.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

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
    record: CheckpointRecord,
    /// Relative path -> hex SHA-256 of original content (`None` if file did not exist).
    files: BTreeMap<String, Option<String>>,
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
            .is_ok_and(|o| o.status.success())
    }

    /// Create a checkpoint capturing the current working tree (including untracked files).
    pub fn create(&self, note: &str) -> Result<CheckpointRecord, CheckpointError> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let id = format!("cp-{now}-{}", std::process::id());

        if self.is_git_repo() {
            self.create_git_checkpoint(&id, now, note)
        } else {
            self.create_snapshot_checkpoint(&id, now, note)
        }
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
                if let Ok(raw) = fs::read_to_string(&p) {
                    if let Ok(rec) = serde_json::from_str::<CheckpointRecord>(&raw) {
                        records.push(rec);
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

        if let Some(git_ref) = &target.git_ref {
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
        let dir = self.checkpoints_meta_dir();
        fs::create_dir_all(&dir).map_err(|e| CheckpointError::Io {
            message: e.to_string(),
        })?;
        let path = dir.join(format!("{}.json", record.id));
        let json = serde_json::to_string_pretty(record).map_err(|e| CheckpointError::Io {
            message: e.to_string(),
        })?;
        fs::write(path, json).map_err(|e| CheckpointError::Io {
            message: e.to_string(),
        })
    }

    fn create_git_checkpoint(
        &self,
        id: &str,
        created_at: u64,
        note: &str,
    ) -> Result<CheckpointRecord, CheckpointError> {
        // Use a temporary git index so the user's real index and HEAD are untouched.
        let tmp_index = self.kodai_dir.join(format!("tmp-index-{id}"));
        if let Some(parent) = tmp_index.parent() {
            fs::create_dir_all(parent).map_err(|e| CheckpointError::Io {
                message: e.to_string(),
            })?;
        }
        let _ = fs::remove_file(&tmp_index);

        let add_out = Command::new("git")
            .args(["add", "-A"])
            .env("GIT_INDEX_FILE", &tmp_index)
            .current_dir(&self.workspace)
            .output()
            .map_err(|e| CheckpointError::Git {
                message: e.to_string(),
            })?;
        if !add_out.status.success() {
            let _ = fs::remove_file(&tmp_index);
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
        let _ = fs::remove_file(&tmp_index);
        if !tree_out.status.success() {
            return Err(CheckpointError::Git {
                message: String::from_utf8_lossy(&tree_out.stderr).to_string(),
            });
        }
        let tree_sha = String::from_utf8_lossy(&tree_out.stdout).trim().to_string();

        let commit_out = Command::new("git")
            .args(["commit-tree", &tree_sha, "-m", note])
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

        let git_ref = format!("refs/kodai/checkpoints/{id}");
        let ref_out = Command::new("git")
            .args(["update-ref", &git_ref, &commit_sha])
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
        // Read checkpoint tree into a temporary index, then checkout all files and clean extras.
        let tmp_index = self.kodai_dir.join("tmp-restore-index");
        let _ = fs::remove_file(&tmp_index);

        let read_out = Command::new("git")
            .args(["read-tree", git_ref])
            .env("GIT_INDEX_FILE", &tmp_index)
            .current_dir(&self.workspace)
            .output()
            .map_err(|e| CheckpointError::Git {
                message: e.to_string(),
            })?;
        if !read_out.status.success() {
            let _ = fs::remove_file(&tmp_index);
            return Err(CheckpointError::Git {
                message: String::from_utf8_lossy(&read_out.stderr).to_string(),
            });
        }

        // Remove any files not in the checkpoint (except .git and .kodai)
        let ls_curr = collect_workspace_files(&self.workspace, &self.workspace)?;
        let ls_tree = Command::new("git")
            .args(["ls-tree", "-r", "--name-only", "-z", git_ref])
            .current_dir(&self.workspace)
            .output()
            .map_err(|e| CheckpointError::Git {
                message: e.to_string(),
            })?;
        let keep_set: std::collections::HashSet<String> = String::from_utf8_lossy(&ls_tree.stdout)
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();

        for rel in ls_curr {
            if !keep_set.contains(&rel) {
                let _ = fs::remove_file(self.workspace.join(&rel));
            }
        }

        let co_out = Command::new("git")
            .args(["checkout-index", "-a", "-f"])
            .env("GIT_INDEX_FILE", &tmp_index)
            .current_dir(&self.workspace)
            .output()
            .map_err(|e| CheckpointError::Git {
                message: e.to_string(),
            })?;
        let _ = fs::remove_file(&tmp_index);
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
        for rel in rel_files {
            let abs = self.workspace.join(&rel);
            let data = fs::read(&abs).map_err(|e| CheckpointError::Io {
                message: e.to_string(),
            })?;
            let hash = sha256_hex(&data);
            let blob_path = blobs_dir.join(&hash);
            if !blob_path.exists() {
                fs::write(&blob_path, &data).map_err(|e| CheckpointError::Io {
                    message: e.to_string(),
                })?;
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
        };
        let manifest_json =
            serde_json::to_string_pretty(&manifest).map_err(|e| CheckpointError::Io {
                message: e.to_string(),
            })?;
        fs::write(manifests_dir.join(format!("{id}.json")), manifest_json).map_err(|e| {
            CheckpointError::Io {
                message: e.to_string(),
            }
        })?;
        self.save_record(&record)?;
        Ok(record)
    }

    fn restore_snapshot_checkpoint(&self, id: &str) -> Result<(), CheckpointError> {
        let manifest_path = self
            .snapshots_dir()
            .join("manifests")
            .join(format!("{id}.json"));
        let raw = fs::read_to_string(&manifest_path)
            .map_err(|_| CheckpointError::NotFound { id: id.to_string() })?;
        let manifest: SnapshotManifest =
            serde_json::from_str(&raw).map_err(|e| CheckpointError::Io {
                message: e.to_string(),
            })?;

        let curr_files = collect_workspace_files(&self.workspace, &self.workspace)?;
        for rel in curr_files {
            if !manifest.files.contains_key(&rel) {
                let _ = fs::remove_file(self.workspace.join(&rel));
            }
        }

        let blobs_dir = self.snapshots_dir().join("blobs");
        for (rel, maybe_hash) in manifest.files {
            let abs = self.workspace.join(&rel);
            match maybe_hash {
                Some(hash) => {
                    let data = fs::read(blobs_dir.join(hash)).map_err(|e| CheckpointError::Io {
                        message: e.to_string(),
                    })?;
                    if let Some(parent) = abs.parent() {
                        fs::create_dir_all(parent).map_err(|e| CheckpointError::Io {
                            message: e.to_string(),
                        })?;
                    }
                    fs::write(&abs, &data).map_err(|e| CheckpointError::Io {
                        message: e.to_string(),
                    })?;
                }
                None => {
                    let _ = fs::remove_file(&abs);
                }
            }
        }
        Ok(())
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn collect_workspace_files(root: &Path, dir: &Path) -> Result<Vec<String>, CheckpointError> {
    let mut out = Vec::new();
    let entries = fs::read_dir(dir).map_err(|e| CheckpointError::Io {
        message: e.to_string(),
    })?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name == ".git" || name == ".kodai" || name == "target" {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            out.extend(collect_workspace_files(root, &path)?);
        } else if path.is_file() {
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
}
