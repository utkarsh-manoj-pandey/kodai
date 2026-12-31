//! SQLite global model registry (`<data>/kodai.db`, `models` table per `16_data_model.md`).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::error::ModelError;

/// Registered local GGUF model row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRecord {
    /// Stable model identifier (e.g. `qwen2.5-coder-3b-instruct-q4_k_m`).
    pub id: String,
    /// On-disk `.gguf` file path.
    pub path: PathBuf,
    /// Lowercase hex SHA-256 digest (stored as raw 32-byte BLOB in SQLite when known).
    pub sha256_hex: String,
    /// Quantization tag (`Q4_K_M`, etc.).
    pub quant: Option<String>,
    /// File size in bytes.
    pub size_bytes: u64,
    /// Model architecture/family (`llama`, `qwen2`, etc.).
    pub family: Option<String>,
    /// Advertised context window from GGUF header.
    pub ctx_advertised: Option<u32>,
    /// Unix timestamp (seconds) when last used or pulled.
    pub last_used: u64,
}

/// SQLite-backed model registry.
pub struct ModelRegistry {
    conn: Connection,
    db_path: PathBuf,
}

impl ModelRegistry {
    /// Open (or initialize) `<data_dir>/kodai.db` with WAL mode and low-RAM cache settings.
    pub fn open_in_data_dir(data_dir: &Path) -> Result<Self, ModelError> {
        std::fs::create_dir_all(data_dir).map_err(|source| ModelError::Io {
            op: "create data directory for kodai.db",
            source,
        })?;
        Self::open(&data_dir.join("kodai.db"))
    }

    /// Open (or initialize) the SQLite registry at `db_path`.
    pub fn open(db_path: &Path) -> Result<Self, ModelError> {
        let conn = Connection::open(db_path).map_err(|source| ModelError::Database {
            op: "open kodai.db",
            source,
        })?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA cache_size = -2000;
             PRAGMA mmap_size = 16777216;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS schema_version (
                 version INTEGER PRIMARY KEY
             );
             INSERT OR IGNORE INTO schema_version (version) VALUES (1);
             CREATE TABLE IF NOT EXISTS models (
                 id TEXT PRIMARY KEY,
                 path TEXT,
                 sha256 BLOB,
                 quant TEXT,
                 size_bytes INTEGER,
                 family TEXT,
                 ctx_advertised INTEGER,
                 last_used INTEGER
             );",
        )
        .map_err(|source| ModelError::Database {
            op: "initialize models table",
            source,
        })?;
        Ok(Self {
            conn,
            db_path: db_path.to_path_buf(),
        })
    }

    /// Path to the backing SQLite file.
    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Insert or update a model record.
    pub fn upsert(&self, rec: &ModelRecord) -> Result<(), ModelError> {
        let sha_trimmed = rec.sha256_hex.trim();
        let sha_blob = if sha_trimmed.is_empty() {
            Vec::new()
        } else {
            if sha_trimmed.len() != 64 || !sha_trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(ModelError::InvalidSpec {
                    spec: rec.sha256_hex.clone(),
                    reason: "model sha256_hex must be empty or 64 ASCII hex characters".to_string(),
                });
            }
            hex_decode(sha_trimmed).ok_or_else(|| ModelError::InvalidSpec {
                spec: rec.sha256_hex.clone(),
                reason: "invalid hex encoding in model sha256_hex".to_string(),
            })?
        };
        let size_i64 = i64::try_from(rec.size_bytes).map_err(|_| ModelError::InvalidSpec {
            spec: rec.size_bytes.to_string(),
            reason: "model size_bytes exceeds SQLite INTEGER range".to_string(),
        })?;
        let last_used_i64 = i64::try_from(rec.last_used).map_err(|_| ModelError::InvalidSpec {
            spec: rec.last_used.to_string(),
            reason: "model last_used timestamp exceeds SQLite INTEGER range".to_string(),
        })?;
        self.conn
            .execute(
                "INSERT INTO models (id, path, sha256, quant, size_bytes, family, ctx_advertised, last_used)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(id) DO UPDATE SET
                   path = excluded.path,
                   sha256 = excluded.sha256,
                   quant = excluded.quant,
                   size_bytes = excluded.size_bytes,
                   family = excluded.family,
                   ctx_advertised = excluded.ctx_advertised,
                   last_used = excluded.last_used",
                params![
                    rec.id,
                    rec.path.to_string_lossy().as_ref(),
                    sha_blob,
                    rec.quant,
                    size_i64,
                    rec.family,
                    rec.ctx_advertised.map(i64::from),
                    last_used_i64,
                ],
            )
            .map_err(|source| ModelError::Database {
                op: "upsert model",
                source,
            })?;
        Ok(())
    }

    /// Fetch a model by `id` or exact file path.
    pub fn get(&self, id_or_path: &str) -> Result<Option<ModelRecord>, ModelError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, path, sha256, quant, size_bytes, family, ctx_advertised, last_used
                 FROM models WHERE id = ?1 OR path = ?1 LIMIT 1",
            )
            .map_err(|source| ModelError::Database {
                op: "prepare get model",
                source,
            })?;
        stmt.query_row(params![id_or_path], row_to_record)
            .optional()
            .map_err(|source| ModelError::Database {
                op: "query model",
                source,
            })
    }

    /// List all registered models ordered by `last_used` descending.
    pub fn list(&self) -> Result<Vec<ModelRecord>, ModelError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, path, sha256, quant, size_bytes, family, ctx_advertised, last_used
                 FROM models ORDER BY last_used DESC, id ASC",
            )
            .map_err(|source| ModelError::Database {
                op: "prepare list models",
                source,
            })?;
        let rows = stmt
            .query_map([], row_to_record)
            .map_err(|source| ModelError::Database {
                op: "map model rows",
                source,
            })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|source| ModelError::Database {
                op: "read model row",
                source,
            })?);
        }
        Ok(out)
    }

    /// Update `last_used` timestamp to now.
    pub fn touch(&self, id: &str) -> Result<(), ModelError> {
        let now = now_unix_secs() as i64;
        self.conn
            .execute(
                "UPDATE models SET last_used = ?1 WHERE id = ?2",
                params![now, id],
            )
            .map_err(|source| ModelError::Database {
                op: "touch model last_used",
                source,
            })?;
        Ok(())
    }

    /// Remove a model from the registry and optionally delete its `.gguf` file on disk.
    /// File deletion is strictly confined to `<data>/models/` and runs before removing the DB row.
    pub fn remove(&self, id: &str, delete_file: bool) -> Result<ModelRecord, ModelError> {
        let rec = self
            .get(id)?
            .ok_or_else(|| ModelError::NotFound { id: id.to_string() })?;
        if delete_file && rec.path.symlink_metadata().is_ok() {
            let models_dir = self
                .db_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("models");
            let canon_models =
                std::fs::canonicalize(&models_dir).map_err(|source| ModelError::Io {
                    op: "canonicalize models directory",
                    source,
                })?;
            let canon_target =
                std::fs::canonicalize(&rec.path).map_err(|source| ModelError::Io {
                    op: "canonicalize model file path",
                    source,
                })?;
            if !canon_target.starts_with(&canon_models) || canon_target == canon_models {
                return Err(ModelError::InvalidSpec {
                    spec: rec.path.display().to_string(),
                    reason: format!(
                        "refused to delete model file outside managed models directory '{}'",
                        canon_models.display()
                    ),
                });
            }
            if let Err(source) = std::fs::remove_file(&canon_target) {
                if source.kind() != std::io::ErrorKind::NotFound {
                    return Err(ModelError::Io {
                        op: "remove model file",
                        source,
                    });
                }
            }
        }
        self.conn
            .execute("DELETE FROM models WHERE id = ?1", params![rec.id])
            .map_err(|source| ModelError::Database {
                op: "delete model row",
                source,
            })?;
        Ok(rec)
    }

    /// Return models that would be removed by [`Self::gc`] without deleting anything.
    /// Missing-on-disk rows are classified separately so they never consume `keep_recent` slots.
    pub fn gc_candidates(
        &self,
        keep_recent: usize,
        max_age_secs: Option<u64>,
    ) -> Result<Vec<ModelRecord>, ModelError> {
        let all = self.list()?;
        let now = now_unix_secs();
        let mut candidates = Vec::new();
        let mut live_idx = 0_usize;
        for rec in all {
            if !rec.path.exists() {
                candidates.push(rec);
                continue;
            }
            let expired = max_age_secs.is_some_and(|max_age| {
                live_idx >= keep_recent && now.saturating_sub(rec.last_used) > max_age
            });
            live_idx += 1;
            if expired {
                candidates.push(rec);
            }
        }
        Ok(candidates)
    }

    /// Garbage-collect stale models:
    /// - Removes entries whose `.gguf` file no longer exists on disk.
    /// - Optionally removes live entries older than `max_age_secs` while keeping at least `keep_recent` live models.
    pub fn gc(
        &self,
        keep_recent: usize,
        max_age_secs: Option<u64>,
        delete_files: bool,
    ) -> Result<Vec<ModelRecord>, ModelError> {
        let candidates = self.gc_candidates(keep_recent, max_age_secs)?;
        let mut removed = Vec::new();
        for rec in candidates {
            let missing_on_disk = !rec.path.exists();
            self.remove(&rec.id, delete_files && !missing_on_disk)?;
            removed.push(rec);
        }
        Ok(removed)
    }
}

fn row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<ModelRecord> {
    let id: String = row.get(0)?;
    let path_str: Option<String> = row.get(1)?;
    let sha_blob: Option<Vec<u8>> = row.get(2)?;
    let quant: Option<String> = row.get(3)?;
    let size_bytes: Option<i64> = row.get(4)?;
    let family: Option<String> = row.get(5)?;
    let ctx_advertised: Option<i64> = row.get(6)?;
    let last_used: Option<i64> = row.get(7)?;
    Ok(ModelRecord {
        id,
        path: PathBuf::from(path_str.unwrap_or_default()),
        sha256_hex: sha_blob.as_deref().map(hex_encode).unwrap_or_default(),
        quant,
        size_bytes: size_bytes.unwrap_or(0).max(0) as u64,
        family,
        ctx_advertised: ctx_advertised.and_then(|v| u32::try_from(v).ok()),
        last_used: last_used.unwrap_or(0).max(0) as u64,
    })
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn hex_decode(hex: &str) -> Option<Vec<u8>> {
    let trimmed = hex.trim();
    if !trimmed.len().is_multiple_of(2) || trimmed.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(trimmed.len() / 2);
    for i in (0..trimmed.len()).step_by(2) {
        let byte = u8::from_str_radix(&trimmed[i..i + 2], 16).ok()?;
        out.push(byte);
    }
    Some(out)
}

/// Current Unix timestamp in seconds.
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
    fn sqlite_registry_crud_and_gc() {
        let tmp = TempDir::new().expect("tempdir");
        let reg = ModelRegistry::open_in_data_dir(tmp.path()).expect("open db");
        let models_dir = tmp.path().join("models");
        std::fs::create_dir_all(&models_dir).expect("mkdir models");
        let model_a = models_dir.join("a.gguf");
        let model_b = models_dir.join("b.gguf");
        let outside = tmp.path().join("outside.gguf");
        std::fs::write(&model_a, b"gguf-a").expect("write a");
        std::fs::write(&model_b, b"gguf-b").expect("write b");
        std::fs::write(&outside, b"keep-me").expect("write outside");

        reg.upsert(&ModelRecord {
            id: "missing".into(),
            path: models_dir.join("gone.gguf"),
            sha256_hex: "cc".repeat(32),
            quant: Some("Q4_K_M".into()),
            size_bytes: 0,
            family: None,
            ctx_advertised: None,
            last_used: 999_999_999_999, // newest but missing on disk
        })
        .expect("upsert missing");

        reg.upsert(&ModelRecord {
            id: "a".into(),
            path: model_a.clone(),
            sha256_hex: "aa".repeat(32),
            quant: Some("Q4_K_M".into()),
            size_bytes: 6,
            family: Some("qwen2".into()),
            ctx_advertised: Some(32768),
            last_used: 2000,
        })
        .expect("upsert a");

        reg.upsert(&ModelRecord {
            id: "b".into(),
            path: model_b.clone(),
            sha256_hex: "bb".repeat(32),
            quant: Some("Q4_K_M".into()),
            size_bytes: 6,
            family: Some("llama".into()),
            ctx_advertised: Some(8192),
            last_used: 100, // old
        })
        .expect("upsert b");

        let list = reg.list().expect("list");
        assert_eq!(list.len(), 3);

        // GC keeping 1 live model removes missing entry AND old `b`, preserving live `a`.
        let removed = reg.gc(1, Some(60), true).expect("gc");
        assert_eq!(removed.len(), 2);
        assert!(removed.iter().any(|r| r.id == "missing"));
        assert!(removed.iter().any(|r| r.id == "b"));
        assert!(!model_b.exists());
        assert!(model_a.exists());

        // Refuses to delete files outside `<data>/models/`.
        reg.upsert(&ModelRecord {
            id: "ext".into(),
            path: outside.clone(),
            sha256_hex: "dd".repeat(32),
            quant: None,
            size_bytes: 7,
            family: None,
            ctx_advertised: None,
            last_used: 1000,
        })
        .expect("upsert ext");
        assert!(reg.remove("ext", true).is_err());
        assert!(outside.exists());

        // Invalid SHA-256 rejected on upsert.
        assert!(reg
            .upsert(&ModelRecord {
                id: "badsha".into(),
                path: model_a,
                sha256_hex: "not-hex".into(),
                quant: None,
                size_bytes: 6,
                family: None,
                ctx_advertised: None,
                last_used: 10,
            })
            .is_err());
    }
}
