//! Incremental workspace indexer with `.gitignore` + `.kodaiignore`, BLAKE3 hashing,
//! bounded queues, pause/throttle control (K1 hook), and binary/size caps.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};

use crate::error::IndexError;
use crate::extract::extract_file;
use crate::language::LanguageId;
use crate::store::{FileUpsert, IndexStore, OwnedFileUpsert};

/// Bounded transaction flush batch size (keeps peak indexer memory tiny while cutting WAL commits).
const UPSERT_BATCH_SIZE: usize = 256;

/// Default max file size to parse/index for symbols and FTS (1 MiB).
pub const DEFAULT_MAX_FILE_BYTES: u64 = 1_048_576;
/// Default max characters indexed into FTS5 per file (128 KiB).
pub const DEFAULT_MAX_FTS_BYTES: usize = 128 * 1024;
/// Default bounded queue depth for watcher/batch updates.
pub const DEFAULT_MAX_QUEUE_ITEMS: usize = 4_096;

/// Configuration for incremental indexing.
#[derive(Debug, Clone)]
pub struct IndexerConfig {
    /// Maximum file size in bytes (larger files are skipped).
    pub max_file_bytes: u64,
    /// Maximum UTF-8 prefix bytes stored in FTS5 per file.
    pub max_fts_bytes: usize,
    /// Bounded work-queue capacity.
    pub max_queue_items: usize,
}

impl Default for IndexerConfig {
    fn default() -> Self {
        Self {
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_fts_bytes: DEFAULT_MAX_FTS_BYTES,
            max_queue_items: DEFAULT_MAX_QUEUE_ITEMS,
        }
    }
}

/// Shared pause/resume controller (hook for the K1 RAM Governor in M05).
#[derive(Debug, Clone, Default)]
pub struct IndexController {
    paused: Arc<AtomicBool>,
}

impl IndexController {
    /// Create a running (unpaused) controller.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Pause indexing (under memory pressure).
    pub fn pause(&self) {
        self.paused.store(true, Ordering::Release);
    }

    /// Resume indexing.
    pub fn resume(&self) {
        self.paused.store(false, Ordering::Release);
    }

    /// Return true when indexing is paused.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }
}

/// Summary report returned after indexing a workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexReport {
    /// Total eligible files discovered.
    pub files_seen: usize,
    /// Files parsed and written (new or modified).
    pub files_updated: usize,
    /// Files skipped because hash/size/mtime matched.
    pub files_unchanged: usize,
    /// Files skipped because oversized or binary.
    pub files_skipped: usize,
    /// Previously indexed files deleted/pruned.
    pub files_removed: usize,
    /// Resolved import edges after updating.
    pub imports_resolved: usize,
    /// True if stopped early because [`IndexController`] was paused.
    pub paused: bool,
}

/// Perform a full incremental scan of `workspace_root` into `store`.
pub fn index_workspace(
    workspace_root: &Path,
    store: &mut IndexStore,
    cfg: &IndexerConfig,
    controller: &IndexController,
) -> Result<IndexReport, IndexError> {
    let mut report = IndexReport::default();
    let mut live_paths = HashSet::new();
    let mut batch: Vec<OwnedFileUpsert> = Vec::with_capacity(UPSERT_BATCH_SIZE);

    let mut walker = WalkBuilder::new(workspace_root);
    walker
        .hidden(false)
        .require_git(false)
        .add_custom_ignore_filename(".kodaiignore")
        .filter_entry(|e| {
            let name = e.file_name();
            !matches!(
                name.to_str(),
                Some(
                    ".git"
                        | ".kodai"
                        | "target"
                        | "node_modules"
                        | ".venv"
                        | "venv"
                        | "dist"
                        | "build"
                        | "__pycache__"
                )
            )
        });

    for entry in walker.build().flatten() {
        if controller.is_paused() {
            store.upsert_batch(&batch)?;
            report.paused = true;
            return Ok(report);
        }
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let abs = entry.path();
        let Ok(rel) = abs.strip_prefix(workspace_root) else {
            continue;
        };
        let rel_norm = normalize_rel_path(rel);
        live_paths.insert(rel_norm.clone());
        report.files_seen += 1;

        match prepare_single_file(abs, &rel_norm, store, cfg)? {
            PreparedFile::Updated(item) => {
                batch.push(item);
                report.files_updated += 1;
                if batch.len() >= UPSERT_BATCH_SIZE {
                    store.upsert_batch(&batch)?;
                    batch.clear();
                }
            }
            PreparedFile::Unchanged => report.files_unchanged += 1,
            PreparedFile::Skipped => {
                live_paths.remove(&rel_norm);
                report.files_skipped += 1;
            }
            PreparedFile::Removed => {
                live_paths.remove(&rel_norm);
                let _ = store.delete_file(&rel_norm)?;
                report.files_removed += 1;
            }
        }
    }

    if !batch.is_empty() {
        store.upsert_batch(&batch)?;
    }
    report.files_removed += store.prune_missing(&live_paths)?;
    report.imports_resolved = store.resolve_imports()?;
    Ok(report)
}

/// Outcome of indexing one file path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileIndexStatus {
    /// File was newly inserted or re-parsed.
    Updated,
    /// File hash/metadata matched existing index row.
    Unchanged,
    /// File was oversized or binary and skipped.
    Skipped,
    /// File no longer exists and was removed from the index.
    Removed,
}

/// Incrementally index (or remove) a single file given its absolute path.
pub fn index_path(
    workspace_root: &Path,
    abs_path: &Path,
    store: &mut IndexStore,
    cfg: &IndexerConfig,
) -> Result<FileIndexStatus, IndexError> {
    let Ok(rel) = abs_path.strip_prefix(workspace_root) else {
        return Ok(FileIndexStatus::Skipped);
    };
    let rel_norm = normalize_rel_path(rel);
    let status = index_single_file(workspace_root, abs_path, &rel_norm, store, cfg)?;
    if matches!(status, FileIndexStatus::Updated | FileIndexStatus::Removed) {
        let _ = store.resolve_imports()?;
    }
    Ok(status)
}

enum PreparedFile {
    Updated(OwnedFileUpsert),
    Unchanged,
    Skipped,
    Removed,
}

fn prepare_single_file(
    abs_path: &Path,
    rel_norm: &str,
    store: &IndexStore,
    cfg: &IndexerConfig,
) -> Result<PreparedFile, IndexError> {
    if !abs_path.exists() {
        return Ok(PreparedFile::Removed);
    }
    let meta = std::fs::metadata(abs_path).map_err(|source| IndexError::Io {
        op: "stat file",
        path: abs_path.to_path_buf(),
        source,
    })?;
    if !meta.is_file() {
        return Ok(PreparedFile::Skipped);
    }
    let size = meta.len();
    if size > cfg.max_file_bytes {
        return Ok(PreparedFile::Skipped);
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let existing = store.get_file(rel_norm)?;
    if let Some(ref prev) = existing {
        if prev.size == size && prev.mtime == mtime {
            return Ok(PreparedFile::Unchanged);
        }
    }

    let bytes = std::fs::read(abs_path).map_err(|source| IndexError::Io {
        op: "read file for indexing",
        path: abs_path.to_path_buf(),
        source,
    })?;
    if is_binary_bytes(&bytes) {
        return Ok(PreparedFile::Skipped);
    }

    let digest = blake3::hash(&bytes);
    let hash_bytes: [u8; 32] = *digest.as_bytes();
    if let Some(ref prev) = existing {
        if prev.hash.as_slice() == hash_bytes.as_slice() {
            return Ok(PreparedFile::Unchanged);
        }
    }

    let text = match std::str::from_utf8(&bytes) {
        Ok(s) => s,
        Err(_) => return Ok(PreparedFile::Skipped),
    };

    let lang = LanguageId::from_path(abs_path);
    let extraction = match lang {
        Some(l) => extract_file(l, text)?,
        None => Default::default(),
    };
    let fts_slice = truncate_utf8(text, cfg.max_fts_bytes).to_string();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    Ok(PreparedFile::Updated(OwnedFileUpsert {
        rel_path: rel_norm.to_string(),
        lang: lang.map(LanguageId::as_str),
        size,
        mtime,
        hash: hash_bytes,
        indexed_at: now,
        content_for_fts: Some(fts_slice),
        extraction,
        existed: existing.is_some(),
    }))
}

fn index_single_file(
    _workspace_root: &Path,
    abs_path: &Path,
    rel_norm: &str,
    store: &mut IndexStore,
    cfg: &IndexerConfig,
) -> Result<FileIndexStatus, IndexError> {
    match prepare_single_file(abs_path, rel_norm, store, cfg)? {
        PreparedFile::Updated(item) => {
            store.upsert_file(&FileUpsert {
                rel_path: &item.rel_path,
                lang: item.lang,
                size: item.size,
                mtime: item.mtime,
                hash: &item.hash,
                indexed_at: item.indexed_at,
                content_for_fts: item.content_for_fts.as_deref(),
                extraction: &item.extraction,
            })?;
            Ok(FileIndexStatus::Updated)
        }
        PreparedFile::Unchanged => Ok(FileIndexStatus::Unchanged),
        PreparedFile::Skipped => Ok(FileIndexStatus::Skipped),
        PreparedFile::Removed => {
            let removed = store.delete_file(rel_norm)?;
            Ok(if removed {
                FileIndexStatus::Removed
            } else {
                FileIndexStatus::Skipped
            })
        }
    }
}

/// Normalize a relative path to forward slashes for deterministic cross-platform DB keys.
#[must_use]
pub fn normalize_rel_path(rel: &Path) -> String {
    let mut parts = Vec::new();
    for comp in rel.components() {
        let s = comp.as_os_str().to_string_lossy();
        if !s.is_empty() && s != "." {
            parts.push(s.into_owned());
        }
    }
    parts.join("/")
}

/// Return true if `bytes` looks like a binary file (NUL byte in the first 8 KiB).
#[must_use]
pub fn is_binary_bytes(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(8192)];
    sample.contains(&0)
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Helper to build a relative workspace path from a normalized slash string.
#[must_use]
pub fn join_normalized(workspace: &Path, rel_norm: &str) -> PathBuf {
    let mut out = workspace.to_path_buf();
    for part in rel_norm.split('/') {
        if !part.is_empty() {
            out.push(part);
        }
    }
    out
}
