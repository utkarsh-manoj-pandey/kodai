//! SQLite repository index store (`.kodai/index.db`, schema per `16_data_model.md`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::error::IndexError;
use crate::extract::FileExtraction;

/// Maximum rows returned by any query to keep memory bounded.
pub const MAX_QUERY_RESULTS: usize = 200;
/// SQLite memory-map size cap (64 MiB).
const SQLITE_MMAP_BYTES: i64 = 67_108_864;
/// SQLite page cache cap (~4 MiB; negative = KiB).
const SQLITE_CACHE_KIB: i64 = -4_000;

/// Stored metadata for an indexed file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRecord {
    /// SQLite row ID.
    pub id: i64,
    /// Workspace-relative forward-slash path.
    pub path: String,
    /// Language ID (`rust`, `python`, etc.) if recognized.
    pub lang: Option<String>,
    /// File size in bytes.
    pub size: u64,
    /// Last modification time (Unix seconds).
    pub mtime: i64,
    /// BLAKE3 digest (32 bytes).
    pub hash: Vec<u8>,
    /// Timestamp when indexed (Unix seconds).
    pub indexed_at: i64,
}

/// Stored symbol definition returned by queries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolRecord {
    /// SQLite row ID.
    pub id: i64,
    /// Owning file ID.
    pub file_id: i64,
    /// Workspace-relative path of the owning file.
    pub file_path: String,
    /// Symbol name.
    pub name: String,
    /// Symbol kind (`fn`, `struct`, `method`, `class`, etc.).
    pub kind: String,
    /// Compact signature string.
    pub signature: String,
    /// 1-indexed start line (includes attached doc comments/attributes).
    pub start_line: u32,
    /// 1-indexed end line.
    pub end_line: u32,
    /// Optional parent symbol name (e.g. `MyStruct` for a method).
    pub parent_name: Option<String>,
}

/// Stored import edge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportRecord {
    /// Source file path.
    pub file_path: String,
    /// Raw import specifier.
    pub target: String,
    /// Resolved workspace-relative target path if found inside the repo.
    pub resolved_path: Option<String>,
}

/// Full-text search hit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FtsHit {
    /// Workspace-relative path.
    pub path: String,
    /// Compact excerpt snippet.
    pub snippet: String,
    /// FTS5 rank (lower is better).
    pub rank_score: i64,
}

/// Reference match (index-based word-boundary hit).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceHit {
    /// Workspace-relative path.
    pub path: String,
    /// 1-indexed line number.
    pub line: u32,
    /// Trimmed line text.
    pub text: String,
}

/// Summary statistics for `.kodai/index.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexStats {
    /// Indexed file count.
    pub files: u64,
    /// Extracted symbol count.
    pub symbols: u64,
    /// Extracted import edge count.
    pub imports: u64,
    /// On-disk database size in bytes.
    pub db_bytes: u64,
}

/// SQLite-backed repository index.
pub struct IndexStore {
    conn: Connection,
    db_path: PathBuf,
}

/// Payload for inserting or replacing a single file in [`IndexStore::upsert_file`].
pub struct FileUpsert<'a> {
    /// Workspace-relative forward-slash path.
    pub rel_path: &'a str,
    /// Detected language ID.
    pub lang: Option<&'a str>,
    /// File size in bytes.
    pub size: u64,
    /// Modification timestamp (Unix seconds).
    pub mtime: i64,
    /// BLAKE3 digest.
    pub hash: &'a [u8; 32],
    /// Indexing timestamp (Unix seconds).
    pub indexed_at: i64,
    /// Optional UTF-8 text prefix for FTS5 indexing.
    pub content_for_fts: Option<&'a str>,
    /// Extracted symbols and imports.
    pub extraction: &'a FileExtraction,
}

/// Owned payload for batched repository indexing (strictly bounded per flush batch).
pub struct OwnedFileUpsert {
    /// Workspace-relative forward-slash path.
    pub rel_path: String,
    /// Detected language ID.
    pub lang: Option<&'static str>,
    /// File size in bytes.
    pub size: u64,
    /// Modification timestamp (Unix seconds).
    pub mtime: i64,
    /// BLAKE3 digest.
    pub hash: [u8; 32],
    /// Indexing timestamp (Unix seconds).
    pub indexed_at: i64,
    /// Optional UTF-8 text prefix for FTS5 indexing.
    pub content_for_fts: Option<String>,
    /// Extracted symbols and imports.
    pub extraction: FileExtraction,
    /// True when overwriting an existing row (skips unnecessary deletes on initial insert).
    pub existed: bool,
}

impl IndexStore {
    /// Open or initialize `.kodai/index.db` inside `workspace_root`.
    pub fn open_workspace(workspace_root: &Path) -> Result<Self, IndexError> {
        let dir = workspace_root.join(".kodai");
        std::fs::create_dir_all(&dir).map_err(|source| IndexError::Io {
            op: "create .kodai directory",
            path: dir.clone(),
            source,
        })?;
        Self::open(&dir.join("index.db"))
    }

    /// Open or initialize an index database at `db_path`.
    pub fn open(db_path: &Path) -> Result<Self, IndexError> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| IndexError::Io {
                op: "create index db parent dir",
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let conn = Connection::open(db_path).map_err(|source| IndexError::Database {
            op: "open index.db",
            source,
        })?;
        conn.execute_batch(&format!(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA mmap_size = {SQLITE_MMAP_BYTES};
             PRAGMA cache_size = {SQLITE_CACHE_KIB};
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS files (
               id INTEGER PRIMARY KEY,
               path TEXT UNIQUE NOT NULL,
               lang TEXT,
               size INTEGER,
               mtime INTEGER,
               hash BLOB NOT NULL,
               indexed_at INTEGER
             );
             CREATE TABLE IF NOT EXISTS symbols (
               id INTEGER PRIMARY KEY,
               file_id INTEGER REFERENCES files(id) ON DELETE CASCADE,
               name TEXT NOT NULL,
               kind TEXT NOT NULL,
               signature TEXT,
               start_line INTEGER,
               end_line INTEGER,
               parent_id INTEGER
             );
             CREATE INDEX IF NOT EXISTS idx_symbols_name ON symbols(name);
             CREATE INDEX IF NOT EXISTS idx_symbols_file ON symbols(file_id);
             CREATE TABLE IF NOT EXISTS imports (
               file_id INTEGER REFERENCES files(id) ON DELETE CASCADE,
               target TEXT,
               resolved_file_id INTEGER
             );
             CREATE INDEX IF NOT EXISTS idx_imports_file ON imports(file_id);
             CREATE INDEX IF NOT EXISTS idx_imports_resolved ON imports(resolved_file_id);
             CREATE VIRTUAL TABLE IF NOT EXISTS fts_files USING fts5(
               path, content, tokenize='unicode61'
             );"
        ))
        .map_err(|source| IndexError::Database {
            op: "initialize schema",
            source,
        })?;
        Ok(Self {
            conn,
            db_path: db_path.to_path_buf(),
        })
    }

    /// Path to the SQLite database file.
    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Look up existing file metadata by normalized relative path.
    pub fn get_file(&self, rel_path: &str) -> Result<Option<FileRecord>, IndexError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, path, lang, size, mtime, hash, indexed_at FROM files WHERE path = ?1",
            )
            .map_err(|source| IndexError::Database {
                op: "prepare get file",
                source,
            })?;
        stmt.query_row(params![rel_path], |row| {
            Ok(FileRecord {
                id: row.get(0)?,
                path: row.get(1)?,
                lang: row.get(2)?,
                size: row.get::<_, i64>(3)?.max(0) as u64,
                mtime: row.get(4)?,
                hash: row.get(5)?,
                indexed_at: row.get(6)?,
            })
        })
        .optional()
        .map_err(|source| IndexError::Database {
            op: "get file",
            source,
        })
    }

    /// Insert or replace a file record along with its extracted symbols, imports, and FTS entry.
    pub fn upsert_file(&mut self, item: &FileUpsert<'_>) -> Result<i64, IndexError> {
        let tx = self
            .conn
            .transaction()
            .map_err(|source| IndexError::Database {
                op: "begin upsert_file tx",
                source,
            })?;
        let file_id = upsert_file_in_tx(&tx, item, true)?;
        tx.commit().map_err(|source| IndexError::Database {
            op: "commit upsert_file tx",
            source,
        })?;
        Ok(file_id)
    }

    /// Flush a bounded batch of file upserts in a single SQLite transaction.
    pub fn upsert_batch(&mut self, batch: &[OwnedFileUpsert]) -> Result<(), IndexError> {
        if batch.is_empty() {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction()
            .map_err(|source| IndexError::Database {
                op: "begin upsert_batch tx",
                source,
            })?;
        for item in batch {
            let borrowed = FileUpsert {
                rel_path: &item.rel_path,
                lang: item.lang,
                size: item.size,
                mtime: item.mtime,
                hash: &item.hash,
                indexed_at: item.indexed_at,
                content_for_fts: item.content_for_fts.as_deref(),
                extraction: &item.extraction,
            };
            let _ = upsert_file_in_tx(&tx, &borrowed, item.existed)?;
        }
        tx.commit().map_err(|source| IndexError::Database {
            op: "commit upsert_batch tx",
            source,
        })?;
        Ok(())
    }

    /// Delete a file and its dependent symbols, imports, and FTS row.
    pub fn delete_file(&mut self, rel_path: &str) -> Result<bool, IndexError> {
        let tx = self
            .conn
            .transaction()
            .map_err(|source| IndexError::Database {
                op: "begin delete_file tx",
                source,
            })?;
        tx.execute("DELETE FROM fts_files WHERE path = ?1", params![rel_path])
            .map_err(|source| IndexError::Database {
                op: "delete fts row",
                source,
            })?;
        let deleted = tx
            .execute("DELETE FROM files WHERE path = ?1", params![rel_path])
            .map_err(|source| IndexError::Database {
                op: "delete file row",
                source,
            })?;
        tx.commit().map_err(|source| IndexError::Database {
            op: "commit delete_file tx",
            source,
        })?;
        Ok(deleted > 0)
    }

    /// Remove indexed paths not present in `live_paths`.
    pub fn prune_missing(&mut self, live_paths: &HashSet<String>) -> Result<usize, IndexError> {
        let existing = self.all_file_paths()?;
        let mut removed = 0usize;
        for path in existing {
            if !live_paths.contains(&path) && self.delete_file(&path)? {
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Resolve `imports.resolved_file_id` heuristically against indexed file paths.
    pub fn resolve_imports(&mut self) -> Result<usize, IndexError> {
        let files: Vec<(i64, String)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT id, path FROM files ORDER BY path")
                .map_err(|source| IndexError::Database {
                    op: "prepare list files for import resolution",
                    source,
                })?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|source| IndexError::Database {
                    op: "query files for import resolution",
                    source,
                })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(|source| IndexError::Database {
                    op: "read file row",
                    source,
                })?);
            }
            out
        };

        let pending: Vec<(i64, i64, String)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT rowid, file_id, target FROM imports WHERE target IS NOT NULL")
                .map_err(|source| IndexError::Database {
                    op: "prepare list imports",
                    source,
                })?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(|source| IndexError::Database {
                    op: "query imports",
                    source,
                })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(|source| IndexError::Database {
                    op: "read import row",
                    source,
                })?);
            }
            out
        };

        let tx = self
            .conn
            .transaction()
            .map_err(|source| IndexError::Database {
                op: "begin resolve_imports tx",
                source,
            })?;
        // Clear stale resolved edges before recomputing so deleted/renamed targets never linger.
        tx.execute("UPDATE imports SET resolved_file_id = NULL", [])
            .map_err(|source| IndexError::Database {
                op: "clear stale resolved_file_id",
                source,
            })?;
        let mut by_stem: HashMap<String, Vec<i64>> = HashMap::new();
        let mut by_path: HashMap<&str, i64> = HashMap::with_capacity(files.len());
        let mut path_by_id: HashMap<i64, &str> = HashMap::with_capacity(files.len());
        for (id, path) in &files {
            by_path.insert(path.as_str(), *id);
            path_by_id.insert(*id, path.as_str());
            if let Some(stem) = Path::new(path).file_stem().and_then(|s| s.to_str()) {
                by_stem.entry(stem.to_string()).or_default().push(*id);
            }
        }
        let mut resolved_count = 0usize;
        {
            let mut upd = tx
                .prepare("UPDATE imports SET resolved_file_id = ?1 WHERE rowid = ?2")
                .map_err(|source| IndexError::Database {
                    op: "prepare update resolved_file_id",
                    source,
                })?;
            for (rowid, src_file_id, target) in pending {
                let src_path = path_by_id.get(&src_file_id).copied().unwrap_or("");
                let matched =
                    match_import_target_fast(&target, src_path, src_file_id, &by_path, &by_stem);
                if matched.is_some() {
                    upd.execute(params![matched, rowid]).map_err(|source| {
                        IndexError::Database {
                            op: "update resolved_file_id",
                            source,
                        }
                    })?;
                    resolved_count += 1;
                }
            }
        }
        tx.commit().map_err(|source| IndexError::Database {
            op: "commit resolve_imports tx",
            source,
        })?;
        Ok(resolved_count)
    }

    /// Return all indexed workspace-relative paths sorted deterministically.
    pub fn all_file_paths(&self) -> Result<Vec<String>, IndexError> {
        let mut stmt = self
            .conn
            .prepare("SELECT path FROM files ORDER BY path ASC")
            .map_err(|source| IndexError::Database {
                op: "prepare all_file_paths",
                source,
            })?;
        let rows = stmt
            .query_map([], |r| r.get(0))
            .map_err(|source| IndexError::Database {
                op: "query all_file_paths",
                source,
            })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|source| IndexError::Database {
                op: "read file path row",
                source,
            })?);
        }
        Ok(out)
    }

    /// List all symbols in `rel_path` ordered by line number.
    pub fn symbols_in_file(&self, rel_path: &str) -> Result<Vec<SymbolRecord>, IndexError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT s.id, s.file_id, f.path, s.name, s.kind, COALESCE(s.signature, ''),
                        s.start_line, s.end_line, p.name
                 FROM symbols s
                 JOIN files f ON f.id = s.file_id
                 LEFT JOIN symbols p ON p.id = s.parent_id
                 WHERE f.path = ?1
                 ORDER BY s.start_line ASC, s.name ASC
                 LIMIT ?2",
            )
            .map_err(|source| IndexError::Database {
                op: "prepare symbols_in_file",
                source,
            })?;
        collect_symbols(
            &mut stmt,
            params![rel_path, MAX_QUERY_RESULTS as i64],
            "symbols_in_file",
        )
    }

    /// Return all symbols across the repo (capped for bounded memory).
    pub fn all_symbols(&self, limit: usize) -> Result<Vec<SymbolRecord>, IndexError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT s.id, s.file_id, f.path, s.name, s.kind, COALESCE(s.signature, ''),
                        s.start_line, s.end_line, p.name
                 FROM symbols s
                 JOIN files f ON f.id = s.file_id
                 LEFT JOIN symbols p ON p.id = s.parent_id
                 ORDER BY f.path ASC, s.start_line ASC, s.name ASC
                 LIMIT ?1",
            )
            .map_err(|source| IndexError::Database {
                op: "prepare all_symbols",
                source,
            })?;
        collect_symbols(&mut stmt, params![limit as i64], "all_symbols")
    }

    /// Find symbols by exact name, or prefix/substring/fuzzy Levenshtein match when `fuzzy = true`.
    pub fn find_symbol(
        &self,
        name: &str,
        fuzzy: bool,
        limit: usize,
    ) -> Result<Vec<SymbolRecord>, IndexError> {
        let cap = limit.clamp(1, MAX_QUERY_RESULTS);
        let mut stmt = self
            .conn
            .prepare(
                "SELECT s.id, s.file_id, f.path, s.name, s.kind, COALESCE(s.signature, ''),
                        s.start_line, s.end_line, p.name
                 FROM symbols s
                 JOIN files f ON f.id = s.file_id
                 LEFT JOIN symbols p ON p.id = s.parent_id
                 WHERE s.name = ?1
                 ORDER BY f.path ASC, s.start_line ASC
                 LIMIT ?2",
            )
            .map_err(|source| IndexError::Database {
                op: "prepare find_symbol exact",
                source,
            })?;
        let mut results = collect_symbols(&mut stmt, params![name, cap as i64], "find_symbol")?;
        if !fuzzy || !results.is_empty() {
            return Ok(results);
        }

        // Case-insensitive LIKE fallback + Levenshtein ranking over bounded candidates.
        let pattern = format!("%{}%", name.to_ascii_lowercase());
        let mut like_stmt = self
            .conn
            .prepare(
                "SELECT s.id, s.file_id, f.path, s.name, s.kind, COALESCE(s.signature, ''),
                        s.start_line, s.end_line, p.name
                 FROM symbols s
                 JOIN files f ON f.id = s.file_id
                 LEFT JOIN symbols p ON p.id = s.parent_id
                 WHERE LOWER(s.name) LIKE ?1
                 ORDER BY LENGTH(s.name) ASC, f.path ASC, s.start_line ASC
                 LIMIT ?2",
            )
            .map_err(|source| IndexError::Database {
                op: "prepare find_symbol like",
                source,
            })?;
        results = collect_symbols(
            &mut like_stmt,
            params![pattern, (cap * 2) as i64],
            "find_symbol_like",
        )?;
        if results.len() >= cap {
            results.truncate(cap);
            return Ok(results);
        }

        // Full fuzzy edit-distance pass across a bounded symbol slice.
        let candidates = self.all_symbols(10_000)?;
        let query_lower = name.to_ascii_lowercase();
        let max_dist = (query_lower.len() / 2).clamp(1, 3);
        let mut scored: Vec<(usize, SymbolRecord)> = candidates
            .into_iter()
            .filter(|c| !results.iter().any(|r| r.id == c.id))
            .filter_map(|c| {
                let d = levenshtein(&query_lower, &c.name.to_ascii_lowercase());
                if d <= max_dist {
                    Some((d, c))
                } else {
                    None
                }
            })
            .collect();
        scored.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.file_path.cmp(&b.1.file_path))
                .then_with(|| a.1.start_line.cmp(&b.1.start_line))
        });
        for (_, sym) in scored {
            if results.len() >= cap {
                break;
            }
            results.push(sym);
        }
        Ok(results)
    }

    /// Return all import edges in the index.
    pub fn all_imports(&self) -> Result<Vec<ImportRecord>, IndexError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT src.path, i.target, dst.path
                 FROM imports i
                 JOIN files src ON src.id = i.file_id
                 LEFT JOIN files dst ON dst.id = i.resolved_file_id
                 ORDER BY src.path ASC, i.target ASC",
            )
            .map_err(|source| IndexError::Database {
                op: "prepare all_imports",
                source,
            })?;
        let rows = stmt
            .query_map([], |r| {
                Ok(ImportRecord {
                    file_path: r.get(0)?,
                    target: r.get(1)?,
                    resolved_path: r.get(2)?,
                })
            })
            .map_err(|source| IndexError::Database {
                op: "query all_imports",
                source,
            })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|source| IndexError::Database {
                op: "read import record",
                source,
            })?);
        }
        Ok(out)
    }

    /// Find files that import `rel_path` (directly by resolved edge or matching stem).
    pub fn dependents_of_file(&self, rel_path: &str) -> Result<Vec<String>, IndexError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT DISTINCT src.path
                 FROM imports i
                 JOIN files src ON src.id = i.file_id
                 LEFT JOIN files dst ON dst.id = i.resolved_file_id
                 WHERE dst.path = ?1 OR i.target LIKE ?2
                 ORDER BY src.path ASC
                 LIMIT ?3",
            )
            .map_err(|source| IndexError::Database {
                op: "prepare dependents_of_file",
                source,
            })?;
        let stem = Path::new(rel_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(rel_path);
        let like_pat = format!("%{stem}%");
        let rows = stmt
            .query_map(params![rel_path, like_pat, MAX_QUERY_RESULTS as i64], |r| {
                r.get::<_, String>(0)
            })
            .map_err(|source| IndexError::Database {
                op: "query dependents_of_file",
                source,
            })?;
        let mut out = Vec::new();
        for row in rows {
            let p = row.map_err(|source| IndexError::Database {
                op: "read dependent row",
                source,
            })?;
            if p != rel_path {
                out.push(p);
            }
        }
        Ok(out)
    }

    /// Find files referencing `symbol_name` via symbol ownership + dependents/FTS hits.
    pub fn dependents_of_symbol(&self, symbol_name: &str) -> Result<Vec<String>, IndexError> {
        let defs = self.find_symbol(symbol_name, false, 20)?;
        let mut out: Vec<String> = Vec::new();
        for def in &defs {
            for dep in self.dependents_of_file(&def.file_path)? {
                if !out.contains(&dep) {
                    out.push(dep);
                }
            }
        }
        for hit in self.fts_search(symbol_name, 50)? {
            if !out.contains(&hit.path) {
                out.push(hit.path);
            }
        }
        out.sort();
        Ok(out)
    }

    /// Safe full-text search across indexed file contents.
    pub fn fts_search(&self, query: &str, limit: usize) -> Result<Vec<FtsHit>, IndexError> {
        let safe_query = sanitize_fts_query(query);
        if safe_query.is_empty() {
            return Ok(Vec::new());
        }
        let cap = limit.clamp(1, MAX_QUERY_RESULTS);
        let mut stmt = self
            .conn
            .prepare(
                "SELECT path, snippet(fts_files, 1, '[', ']', '…', 16), rank
                 FROM fts_files
                 WHERE fts_files MATCH ?1
                 ORDER BY rank ASC, path ASC
                 LIMIT ?2",
            )
            .map_err(|source| IndexError::Database {
                op: "prepare fts_search",
                source,
            })?;
        let rows = stmt
            .query_map(params![safe_query, cap as i64], |r| {
                let rank_f: f64 = r.get(2)?;
                Ok(FtsHit {
                    path: r.get(0)?,
                    snippet: r.get(1)?,
                    rank_score: (rank_f * 1000.0) as i64,
                })
            })
            .map_err(|source| IndexError::Database {
                op: "query fts_search",
                source,
            })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|source| IndexError::Database {
                op: "read fts hit",
                source,
            })?);
        }
        Ok(out)
    }

    /// Index-based reference search (exact identifier token occurrences inside workspace files).
    pub fn find_references(
        &self,
        workspace_root: &Path,
        symbol: &str,
        limit: usize,
    ) -> Result<Vec<ReferenceHit>, IndexError> {
        let cap = limit.clamp(1, MAX_QUERY_RESULTS);
        let hits = self.fts_search(symbol, cap)?;
        let mut out = Vec::new();
        for hit in hits {
            let full = workspace_root.join(&hit.path);
            let Ok(content) = std::fs::read_to_string(&full) else {
                continue;
            };
            for (idx, line) in content.lines().enumerate() {
                if contains_word(line, symbol) {
                    out.push(ReferenceHit {
                        path: hit.path.clone(),
                        line: idx as u32 + 1,
                        text: line.trim().to_string(),
                    });
                    if out.len() >= cap {
                        return Ok(out);
                    }
                }
            }
        }
        Ok(out)
    }

    /// Return aggregate index counts and DB size.
    pub fn stats(&self) -> Result<IndexStats, IndexError> {
        let files: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0))
            .map_err(|source| IndexError::Database {
                op: "count files",
                source,
            })?;
        let symbols: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM symbols", [], |r| r.get(0))
            .map_err(|source| IndexError::Database {
                op: "count symbols",
                source,
            })?;
        let imports: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM imports", [], |r| r.get(0))
            .map_err(|source| IndexError::Database {
                op: "count imports",
                source,
            })?;
        let db_bytes = std::fs::metadata(&self.db_path)
            .map(|m| m.len())
            .unwrap_or(0);
        Ok(IndexStats {
            files: files.max(0) as u64,
            symbols: symbols.max(0) as u64,
            imports: imports.max(0) as u64,
            db_bytes,
        })
    }
}

fn collect_symbols(
    stmt: &mut rusqlite::Statement<'_>,
    params: impl rusqlite::Params,
    op: &'static str,
) -> Result<Vec<SymbolRecord>, IndexError> {
    let rows = stmt
        .query_map(params, |r| {
            Ok(SymbolRecord {
                id: r.get(0)?,
                file_id: r.get(1)?,
                file_path: r.get(2)?,
                name: r.get(3)?,
                kind: r.get(4)?,
                signature: r.get(5)?,
                start_line: r.get::<_, i64>(6)?.max(1) as u32,
                end_line: r.get::<_, i64>(7)?.max(1) as u32,
                parent_name: r.get(8)?,
            })
        })
        .map_err(|source| IndexError::Database { op, source })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|source| IndexError::Database { op, source })?);
    }
    Ok(out)
}

fn upsert_file_in_tx(
    tx: &rusqlite::Transaction<'_>,
    item: &FileUpsert<'_>,
    existed: bool,
) -> Result<i64, IndexError> {
    let mut stmt_file = tx
        .prepare(
            "INSERT INTO files (path, lang, size, mtime, hash, indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(path) DO UPDATE SET
               lang = excluded.lang,
               size = excluded.size,
               mtime = excluded.mtime,
               hash = excluded.hash,
               indexed_at = excluded.indexed_at",
        )
        .map_err(|source| IndexError::Database {
            op: "prepare upsert file row",
            source,
        })?;
    stmt_file
        .execute(params![
            item.rel_path,
            item.lang,
            item.size as i64,
            item.mtime,
            item.hash.as_slice(),
            item.indexed_at
        ])
        .map_err(|source| IndexError::Database {
            op: "upsert file row",
            source,
        })?;

    let file_id: i64 = if existed {
        let mut q = tx
            .prepare("SELECT id FROM files WHERE path = ?1")
            .map_err(|source| IndexError::Database {
                op: "prepare fetch file id",
                source,
            })?;
        q.query_row(params![item.rel_path], |row| row.get(0))
            .map_err(|source| IndexError::Database {
                op: "fetch file id",
                source,
            })?
    } else {
        tx.last_insert_rowid()
    };

    if existed {
        let mut d1 = tx
            .prepare("DELETE FROM symbols WHERE file_id = ?1")
            .map_err(|source| IndexError::Database {
                op: "prepare clear old symbols",
                source,
            })?;
        d1.execute(params![file_id])
            .map_err(|source| IndexError::Database {
                op: "clear old symbols",
                source,
            })?;
        let mut d2 = tx
            .prepare("DELETE FROM imports WHERE file_id = ?1")
            .map_err(|source| IndexError::Database {
                op: "prepare clear old imports",
                source,
            })?;
        d2.execute(params![file_id])
            .map_err(|source| IndexError::Database {
                op: "clear old imports",
                source,
            })?;
        let mut d3 = tx
            .prepare("DELETE FROM fts_files WHERE path = ?1")
            .map_err(|source| IndexError::Database {
                op: "prepare clear old fts row",
                source,
            })?;
        d3.execute(params![item.rel_path])
            .map_err(|source| IndexError::Database {
                op: "clear old fts row",
                source,
            })?;
    }

    let mut ins_sym = tx
        .prepare(
            "INSERT INTO symbols (file_id, name, kind, signature, start_line, end_line, parent_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )
        .map_err(|source| IndexError::Database {
            op: "prepare insert symbol",
            source,
        })?;
    let mut sym_ids = Vec::with_capacity(item.extraction.symbols.len());
    for sym in &item.extraction.symbols {
        let parent_id = sym.parent_idx.and_then(|idx| sym_ids.get(idx).copied());
        ins_sym
            .execute(params![
                file_id,
                sym.name,
                sym.kind,
                sym.signature,
                i64::from(sym.start_line),
                i64::from(sym.end_line),
                parent_id,
            ])
            .map_err(|source| IndexError::Database {
                op: "insert symbol",
                source,
            })?;
        sym_ids.push(tx.last_insert_rowid());
    }

    let mut ins_imp = tx
        .prepare("INSERT INTO imports (file_id, target, resolved_file_id) VALUES (?1, ?2, NULL)")
        .map_err(|source| IndexError::Database {
            op: "prepare insert import",
            source,
        })?;
    for imp in &item.extraction.imports {
        ins_imp
            .execute(params![file_id, imp.target])
            .map_err(|source| IndexError::Database {
                op: "insert import",
                source,
            })?;
    }

    if let Some(content) = item.content_for_fts {
        let mut ins_fts = tx
            .prepare("INSERT INTO fts_files (path, content) VALUES (?1, ?2)")
            .map_err(|source| IndexError::Database {
                op: "prepare insert fts content",
                source,
            })?;
        ins_fts
            .execute(params![item.rel_path, content])
            .map_err(|source| IndexError::Database {
                op: "insert fts content",
                source,
            })?;
    }

    Ok(file_id)
}

fn match_import_target_fast(
    target: &str,
    src_path: &str,
    src_file_id: i64,
    by_path: &HashMap<&str, i64>,
    by_stem: &HashMap<String, Vec<i64>>,
) -> Option<i64> {
    let trimmed = target.trim();
    // Handle relative JS/TS/Python imports (`./foo`, `./foo.ts`, `../utils`) first.
    if trimmed.starts_with("./") || trimmed.starts_with("../") {
        let base_dir = Path::new(src_path)
            .parent()
            .unwrap_or_else(|| Path::new(""));
        let joined = normalize_joined_rel(base_dir, trimmed);
        if let Some(id) = by_path.get(joined.as_str()) {
            if *id != src_file_id {
                return Some(*id);
            }
        }
        for ext in ["ts", "tsx", "js", "jsx", "mts", "cts", "mjs", "cjs", "py"] {
            let cand = format!("{joined}.{ext}");
            if let Some(id) = by_path.get(cand.as_str()) {
                if *id != src_file_id {
                    return Some(*id);
                }
            }
            let idx_cand = format!("{joined}/index.{ext}");
            if let Some(id) = by_path.get(idx_cand.as_str()) {
                if *id != src_file_id {
                    return Some(*id);
                }
            }
        }
    }

    let cleaned = trimmed.replace("::", "/").replace('.', "/");
    let last_seg = cleaned.rsplit('/').find(|s| !s.is_empty() && *s != "*")?;
    // Avoid spurious cross-repo matches on ultra-generic file stems.
    if matches!(
        last_seg,
        "index" | "mod" | "lib" | "main" | "ts" | "js" | "py" | "rs" | "go"
    ) {
        return None;
    }
    let ids = by_stem.get(last_seg)?;
    ids.iter().copied().find(|id| *id != src_file_id)
}

fn normalize_joined_rel(base_dir: &Path, rel: &str) -> String {
    let mut parts: Vec<String> = base_dir
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    for seg in rel.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                let _ = parts.pop();
            }
            other => parts.push(other.to_string()),
        }
    }
    parts.join("/")
}

/// Turn arbitrary text into a safe FTS5 MATCH query (quoted tokens joined by spaces).
#[must_use]
pub fn sanitize_fts_query(raw: &str) -> String {
    raw.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|tok| !tok.is_empty())
        .take(16)
        .map(|tok| format!("\"{tok}\""))
        .collect::<Vec<_>>()
        .join(" ")
}

fn contains_word(line: &str, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    let bytes = line.as_bytes();
    let mut search_from = 0;
    while let Some(pos) = line[search_from..].find(word) {
        let abs = search_from + pos;
        let before_ok = abs == 0 || !is_ident_char(bytes[abs - 1] as char);
        let after_pos = abs + word.len();
        let after_ok = after_pos >= bytes.len() || !is_ident_char(bytes[after_pos] as char);
        if before_ok && after_ok {
            return true;
        }
        search_from = after_pos;
    }
    false
}

const fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Standard Levenshtein distance for fuzzy symbol matching.
#[must_use]
pub fn levenshtein(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    if a_chars.is_empty() {
        return b_chars.len();
    }
    if b_chars.is_empty() {
        return a_chars.len();
    }
    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut curr: Vec<usize> = vec![0; b_chars.len() + 1];
    for (i, ac) in a_chars.iter().enumerate() {
        curr[0] = i + 1;
        for (j, bc) in b_chars.iter().enumerate() {
            let cost = usize::from(ac != bc);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b_chars.len()]
}
