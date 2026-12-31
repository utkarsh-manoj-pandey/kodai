//! SQLite repository index store (`.kodai/index.db`, schema per `16_data_model.md`).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use kodai_safety::{open_verified_read, resolve, Access, Workspace};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::error::IndexError;
use crate::extract::FileExtraction;
use crate::indexer::DEFAULT_MAX_FILE_BYTES;
use crate::language::LanguageId;

/// Maximum rows returned by any query to keep memory bounded.
pub const MAX_QUERY_RESULTS: usize = 200;
/// Maximum rows returned by [`IndexStore::all_symbols`].
const MAX_ALL_SYMBOLS: usize = 50_000;
/// Maximum query length eligible for fuzzy Levenshtein scan.
const MAX_FUZZY_QUERY_CHARS: usize = 64;
/// Maximum bytes kept per line while scanning references.
const MAX_REF_LINE_BYTES: usize = 16 * 1024;
/// SQLite memory-map size cap (64 MiB).
const SQLITE_MMAP_BYTES: i64 = 67_108_864;
/// SQLite page cache cap (~4 MiB; negative = KiB).
const SQLITE_CACHE_KIB: i64 = -4_000;
/// SQLite WAL file size cap (16 MiB).
const SQLITE_JOURNAL_SIZE_LIMIT: i64 = 16_777_216;
/// Current schema user_version (v2 keys `fts_files.rowid = files.id`).
const SCHEMA_VERSION: i64 = 2;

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
    /// Last modification time (Unix nanoseconds, or seconds on v1 rows).
    pub mtime: i64,
    /// BLAKE3 digest (32 bytes).
    pub hash: Vec<u8>,
    /// Timestamp when indexed (Unix nanoseconds, or seconds on v1 rows).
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
    /// Modification timestamp (Unix nanoseconds).
    pub mtime: i64,
    /// BLAKE3 digest.
    pub hash: &'a [u8; 32],
    /// Indexing timestamp (Unix nanoseconds).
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
    /// Modification timestamp (Unix nanoseconds).
    pub mtime: i64,
    /// BLAKE3 digest.
    pub hash: [u8; 32],
    /// Indexing timestamp (Unix nanoseconds).
    pub indexed_at: i64,
    /// Optional UTF-8 text prefix for FTS5 indexing.
    pub content_for_fts: Option<String>,
    /// Extracted symbols and imports.
    pub extraction: FileExtraction,
    /// Informational flag indicating whether the path existed when read.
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
             PRAGMA journal_size_limit = {SQLITE_JOURNAL_SIZE_LIMIT};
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

        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(|source| IndexError::Database {
                op: "read schema version",
                source,
            })?;
        if version < SCHEMA_VERSION {
            // Migrate v1 DBs so `fts_files.rowid` strictly equals `files.id`.
            conn.execute_batch(&format!(
                "DELETE FROM fts_files;
                 UPDATE files SET mtime = -1, hash = X'00';
                 PRAGMA user_version = {SCHEMA_VERSION};"
            ))
            .map_err(|source| IndexError::Database {
                op: "migrate schema to v2",
                source,
            })?;
        }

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
        let file_id = {
            let mut stmts = UpsertStmts::prepare(&tx)?;
            upsert_file_with_stmts(&mut stmts, item)?
        };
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
        {
            let mut stmts = UpsertStmts::prepare(&tx)?;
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
                let _ = upsert_file_with_stmts(&mut stmts, &borrowed)?;
            }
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
        let file_id: Option<i64> = tx
            .query_row(
                "SELECT id FROM files WHERE path = ?1",
                params![rel_path],
                |r| r.get(0),
            )
            .optional()
            .map_err(|source| IndexError::Database {
                op: "lookup file id for delete",
                source,
            })?;
        let Some(id) = file_id else {
            return Ok(false);
        };
        tx.execute("DELETE FROM fts_files WHERE rowid = ?1", params![id])
            .map_err(|source| IndexError::Database {
                op: "delete fts row",
                source,
            })?;
        let deleted = tx
            .execute("DELETE FROM files WHERE id = ?1", params![id])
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
        let files: Vec<(i64, String, Option<String>)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT id, path, lang FROM files ORDER BY path")
                .map_err(|source| IndexError::Database {
                    op: "prepare list files for import resolution",
                    source,
                })?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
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
        let mut meta_by_id: HashMap<i64, (&str, Option<LanguageId>)> =
            HashMap::with_capacity(files.len());
        for (id, path, lang_opt) in &files {
            by_path.insert(path.as_str(), *id);
            let parsed_lang = lang_opt
                .as_deref()
                .and_then(LanguageId::from_name)
                .or_else(|| LanguageId::from_path(Path::new(path)));
            meta_by_id.insert(*id, (path.as_str(), parsed_lang));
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
                let (src_path, src_lang) =
                    meta_by_id.get(&src_file_id).copied().unwrap_or(("", None));
                let matched = match_import_target_fast(
                    &target,
                    src_path,
                    src_lang,
                    src_file_id,
                    &by_path,
                    &by_stem,
                    &meta_by_id,
                );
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

    /// Return all symbols across the repo (clamped to bounded memory).
    pub fn all_symbols(&self, limit: usize) -> Result<Vec<SymbolRecord>, IndexError> {
        let cap = limit.clamp(1, MAX_ALL_SYMBOLS);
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
        collect_symbols(&mut stmt, params![cap as i64], "all_symbols")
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

        // Case-insensitive escaped LIKE fallback + bounded Levenshtein ranking.
        let escaped = escape_like(&name.to_ascii_lowercase());
        let pattern = format!("%{escaped}%");
        let mut like_stmt = self
            .conn
            .prepare(
                "SELECT s.id, s.file_id, f.path, s.name, s.kind, COALESCE(s.signature, ''),
                        s.start_line, s.end_line, p.name
                 FROM symbols s
                 JOIN files f ON f.id = s.file_id
                 LEFT JOIN symbols p ON p.id = s.parent_id
                 WHERE LOWER(s.name) LIKE ?1 ESCAPE '\\'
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

        let query_lower = name.to_ascii_lowercase();
        let query_chars: Vec<char> = query_lower.chars().collect();
        if query_chars.is_empty() || query_chars.len() > MAX_FUZZY_QUERY_CHARS {
            return Ok(results);
        }

        // Full fuzzy edit-distance pass across a bounded symbol slice, reusing DP row buffers.
        let candidates = self.all_symbols(10_000)?;
        let seen_ids: HashSet<i64> = results.iter().map(|r| r.id).collect();
        let max_dist = (query_chars.len() / 2).clamp(1, 3);
        let mut prev_buf = Vec::new();
        let mut curr_buf = Vec::new();
        let mut b_buf = Vec::new();
        let mut scored: Vec<(usize, SymbolRecord)> = candidates
            .into_iter()
            .filter(|c| !seen_ids.contains(&c.id))
            .filter_map(|c| {
                b_buf.clear();
                b_buf.extend(c.name.chars().flat_map(char::to_lowercase));
                if b_buf.len() > MAX_FUZZY_QUERY_CHARS * 2 {
                    return None;
                }
                let d = levenshtein_chars(&query_chars, &b_buf, &mut prev_buf, &mut curr_buf);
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

    /// Find files that import `rel_path` (directly by resolved edge or exact boundary stem match).
    pub fn dependents_of_file(&self, rel_path: &str) -> Result<Vec<String>, IndexError> {
        let stem = Path::new(rel_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(rel_path);
        let esc = escape_like(stem);
        let slash_mid = format!("%/{esc}/%");
        let slash_end = format!("%/{esc}");
        let colon_mid = format!("%::{esc}::%");
        let colon_end = format!("%::{esc}");
        let dot_mid = format!("%.{esc}.%");
        let dot_end = format!("%.{esc}");
        let mut stmt = self
            .conn
            .prepare(
                "SELECT DISTINCT src.path
                 FROM imports i
                 JOIN files src ON src.id = i.file_id
                 LEFT JOIN files dst ON dst.id = i.resolved_file_id
                 WHERE dst.path = ?1
                    OR i.target = ?2
                    OR i.target LIKE ?3 ESCAPE '\\'
                    OR i.target LIKE ?4 ESCAPE '\\'
                    OR i.target LIKE ?5 ESCAPE '\\'
                    OR i.target LIKE ?6 ESCAPE '\\'
                    OR i.target LIKE ?7 ESCAPE '\\'
                    OR i.target LIKE ?8 ESCAPE '\\'
                 ORDER BY src.path ASC
                 LIMIT ?9",
            )
            .map_err(|source| IndexError::Database {
                op: "prepare dependents_of_file",
                source,
            })?;
        let rows = stmt
            .query_map(
                params![
                    rel_path,
                    stem,
                    slash_mid,
                    slash_end,
                    colon_mid,
                    colon_end,
                    dot_mid,
                    dot_end,
                    MAX_QUERY_RESULTS as i64
                ],
                |r| r.get::<_, String>(0),
            )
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
        let mut out: BTreeSet<String> = BTreeSet::new();
        for def in &defs {
            for dep in self.dependents_of_file(&def.file_path)? {
                out.insert(dep);
            }
        }
        for hit in self.fts_search(symbol_name, 50)? {
            out.insert(hit.path);
        }
        Ok(out.into_iter().collect())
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
        let ws = Workspace::new(workspace_root.to_path_buf()).map_err(|e| IndexError::Io {
            op: "initialize safety workspace for find_references",
            path: workspace_root.to_path_buf(),
            source: std::io::Error::other(e.to_string()),
        })?;
        let hits = self.fts_search(symbol, cap)?;
        let mut out = Vec::new();
        let mut line_buf = Vec::new();
        for hit in hits {
            if hit.path.split('/').any(|p| p == "..") {
                continue;
            }
            let Ok(safe) = resolve(&ws, &hit.path, Access::Read) else {
                continue;
            };
            let Ok(lmeta) = std::fs::symlink_metadata(safe.as_path()) else {
                continue;
            };
            if lmeta.file_type().is_symlink() || !lmeta.file_type().is_file() {
                continue;
            }
            if lmeta.len() > DEFAULT_MAX_FILE_BYTES {
                continue;
            }
            let Ok(file) = open_verified_read(&safe) else {
                continue;
            };
            let limited = file.take(DEFAULT_MAX_FILE_BYTES.saturating_add(1));
            let mut reader = BufReader::with_capacity(16 * 1024, limited);
            let mut bytes_seen = 0u64;
            let mut line_no = 0u32;
            while let Ok(Some((consumed, truncated))) =
                read_bounded_line(&mut reader, MAX_REF_LINE_BYTES, &mut line_buf)
            {
                bytes_seen = bytes_seen.saturating_add(consumed);
                if bytes_seen > DEFAULT_MAX_FILE_BYTES {
                    break;
                }
                line_no = line_no.saturating_add(1);
                let line_str = if truncated {
                    decode_utf8_prefix(&line_buf)
                } else {
                    match std::str::from_utf8(&line_buf) {
                        Ok(s) => s,
                        Err(_) => break,
                    }
                };
                if contains_word(line_str, symbol) {
                    out.push(ReferenceHit {
                        path: hit.path.clone(),
                        line: line_no,
                        text: line_str.trim().to_string(),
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

struct UpsertStmts<'tx> {
    upsert_file: rusqlite::Statement<'tx>,
    del_symbols: rusqlite::Statement<'tx>,
    del_imports: rusqlite::Statement<'tx>,
    del_fts: rusqlite::Statement<'tx>,
    ins_sym: rusqlite::Statement<'tx>,
    ins_imp: rusqlite::Statement<'tx>,
    ins_fts: rusqlite::Statement<'tx>,
}

impl<'tx> UpsertStmts<'tx> {
    fn prepare(tx: &'tx rusqlite::Transaction<'_>) -> Result<Self, IndexError> {
        Ok(Self {
            upsert_file: tx
                .prepare(
                    "INSERT INTO files (path, lang, size, mtime, hash, indexed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(path) DO UPDATE SET
                       lang = excluded.lang,
                       size = excluded.size,
                       mtime = excluded.mtime,
                       hash = excluded.hash,
                       indexed_at = excluded.indexed_at
                     RETURNING id",
                )
                .map_err(|source| IndexError::Database {
                    op: "prepare upsert file row",
                    source,
                })?,
            del_symbols: tx
                .prepare("DELETE FROM symbols WHERE file_id = ?1")
                .map_err(|source| IndexError::Database {
                    op: "prepare clear old symbols",
                    source,
                })?,
            del_imports: tx
                .prepare("DELETE FROM imports WHERE file_id = ?1")
                .map_err(|source| IndexError::Database {
                    op: "prepare clear old imports",
                    source,
                })?,
            del_fts: tx
                .prepare("DELETE FROM fts_files WHERE rowid = ?1")
                .map_err(|source| IndexError::Database {
                    op: "prepare clear old fts row",
                    source,
                })?,
            ins_sym: tx
                .prepare(
                    "INSERT INTO symbols (file_id, name, kind, signature, start_line, end_line, parent_id)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )
                .map_err(|source| IndexError::Database {
                    op: "prepare insert symbol",
                    source,
                })?,
            ins_imp: tx
                .prepare(
                    "INSERT INTO imports (file_id, target, resolved_file_id) VALUES (?1, ?2, NULL)",
                )
                .map_err(|source| IndexError::Database {
                    op: "prepare insert import",
                    source,
                })?,
            ins_fts: tx
                .prepare("INSERT INTO fts_files (rowid, path, content) VALUES (?1, ?2, ?3)")
                .map_err(|source| IndexError::Database {
                    op: "prepare insert fts content",
                    source,
                })?,
        })
    }
}

fn upsert_file_with_stmts(
    stmts: &mut UpsertStmts<'_>,
    item: &FileUpsert<'_>,
) -> Result<i64, IndexError> {
    let file_id: i64 = stmts
        .upsert_file
        .query_row(
            params![
                item.rel_path,
                item.lang,
                item.size as i64,
                item.mtime,
                item.hash.as_slice(),
                item.indexed_at
            ],
            |row| row.get(0),
        )
        .map_err(|source| IndexError::Database {
            op: "upsert file row",
            source,
        })?;

    // Always clear previous dependent rows so stale `existed` hints can never duplicate rows.
    stmts
        .del_symbols
        .execute(params![file_id])
        .map_err(|source| IndexError::Database {
            op: "clear old symbols",
            source,
        })?;
    stmts
        .del_imports
        .execute(params![file_id])
        .map_err(|source| IndexError::Database {
            op: "clear old imports",
            source,
        })?;
    stmts
        .del_fts
        .execute(params![file_id])
        .map_err(|source| IndexError::Database {
            op: "clear old fts row",
            source,
        })?;

    let mut sym_ids = Vec::with_capacity(item.extraction.symbols.len());
    for sym in &item.extraction.symbols {
        let parent_id = sym.parent_idx.and_then(|idx| sym_ids.get(idx).copied());
        let sym_id = stmts
            .ins_sym
            .insert(params![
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
        sym_ids.push(sym_id);
    }

    for imp in &item.extraction.imports {
        stmts
            .ins_imp
            .execute(params![file_id, imp.target])
            .map_err(|source| IndexError::Database {
                op: "insert import",
                source,
            })?;
    }

    if let Some(content) = item.content_for_fts {
        stmts
            .ins_fts
            .execute(params![file_id, item.rel_path, content])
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
    src_lang: Option<LanguageId>,
    src_file_id: i64,
    by_path: &HashMap<&str, i64>,
    by_stem: &HashMap<String, Vec<i64>>,
    meta_by_id: &HashMap<i64, (&str, Option<LanguageId>)>,
) -> Option<i64> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 1. Handle JS/TS relative imports (`./foo`, `../utils`).
    if trimmed.starts_with("./") || trimmed.starts_with("../") {
        let base_dir = Path::new(src_path)
            .parent()
            .unwrap_or_else(|| Path::new(""));
        let joined = normalize_joined_rel(base_dir, trimmed);
        if let Some(id) = resolve_candidate_path(&joined, src_file_id, by_path) {
            return Some(id);
        }
    }

    // 2. Handle Python leading-dot relative imports (`.`, `.utils`, `..pkg.mod`).
    if trimmed.starts_with('.') {
        let dots = trimmed.bytes().take_while(|b| *b == b'.').count();
        let rest = &trimmed[dots..];
        let mut base = Path::new(src_path)
            .parent()
            .unwrap_or_else(|| Path::new(""));
        for _ in 1..dots {
            base = base.parent().unwrap_or_else(|| Path::new(""));
        }
        let rel_mod = rest.replace('.', "/");
        if rel_mod.is_empty() {
            let init = if base.as_os_str().is_empty() {
                "__init__.py".to_string()
            } else {
                format!("{}/__init__.py", base.to_string_lossy().replace('\\', "/"))
            };
            if let Some(id) = by_path.get(init.as_str()) {
                if *id != src_file_id {
                    return Some(*id);
                }
            }
            return None;
        }
        let joined = normalize_joined_rel(base, &rel_mod);
        if let Some(id) = resolve_candidate_path(&joined, src_file_id, by_path) {
            return Some(id);
        }
        return None;
    }

    // 3. Walk qualified segments from right to left (`crate::helper::add_nums` -> `helper`).
    let cleaned = trimmed.replace("::", "/").replace('.', "/");
    let segments: Vec<&str> = cleaned
        .split('/')
        .filter(|s| !s.is_empty() && *s != "*")
        .collect();
    for seg in segments.iter().rev() {
        // Avoid spurious cross-repo matches on ultra-generic file stems/keywords.
        if matches!(
            *seg,
            "index"
                | "mod"
                | "lib"
                | "main"
                | "ts"
                | "js"
                | "py"
                | "rs"
                | "go"
                | "crate"
                | "self"
                | "super"
                | "std"
                | "core"
                | "alloc"
        ) {
            continue;
        }
        if let Some(ids) = by_stem.get(*seg) {
            let best = ids
                .iter()
                .copied()
                .filter(|id| *id != src_file_id)
                .filter(|id| {
                    let Some((_, cand_lang)) = meta_by_id.get(id) else {
                        return false;
                    };
                    languages_compatible(src_lang, *cand_lang)
                })
                .max_by_key(|id| {
                    let cand_path = meta_by_id.get(id).map_or("", |(p, _)| *p);
                    (
                        common_dir_prefix_len(src_path, cand_path),
                        std::cmp::Reverse(cand_path),
                    )
                });
            if best.is_some() {
                return best;
            }
        }
    }
    None
}

fn resolve_candidate_path(
    joined: &str,
    src_file_id: i64,
    by_path: &HashMap<&str, i64>,
) -> Option<i64> {
    if let Some(id) = by_path.get(joined) {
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
    let py_init = format!("{joined}/__init__.py");
    if let Some(id) = by_path.get(py_init.as_str()) {
        if *id != src_file_id {
            return Some(*id);
        }
    }
    None
}

fn languages_compatible(src: Option<LanguageId>, dst: Option<LanguageId>) -> bool {
    match (src, dst) {
        (None, _) | (_, None) => true,
        (Some(a), Some(b)) if a == b => true,
        (
            Some(LanguageId::JavaScript | LanguageId::TypeScript | LanguageId::Tsx),
            Some(LanguageId::JavaScript | LanguageId::TypeScript | LanguageId::Tsx),
        ) => true,
        _ => false,
    }
}

fn common_dir_prefix_len(a: &str, b: &str) -> usize {
    let a_dir = a.rsplit_once('/').map_or("", |(d, _)| d);
    let b_dir = b.rsplit_once('/').map_or("", |(d, _)| d);
    if a_dir.is_empty() || b_dir.is_empty() {
        return 0;
    }
    a_dir
        .split('/')
        .zip(b_dir.split('/'))
        .take_while(|(x, y)| x == y)
        .count()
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

fn escape_like(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_line_bytes: usize,
    out: &mut Vec<u8>,
) -> std::io::Result<Option<(u64, bool)>> {
    out.clear();
    let mut consumed = 0u64;
    let mut truncated = false;
    let mut saw_any = false;
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            if !saw_any {
                return Ok(None);
            }
            break;
        }
        saw_any = true;
        if let Some(nl) = buf.iter().position(|b| *b == b'\n') {
            let chunk = &buf[..nl];
            let space = max_line_bytes.saturating_sub(out.len());
            let copy_len = chunk.len().min(space);
            out.extend_from_slice(&chunk[..copy_len]);
            if copy_len < chunk.len() {
                truncated = true;
            }
            let step = nl + 1;
            reader.consume(step);
            consumed = consumed.saturating_add(step as u64);
            break;
        }
        let len = buf.len();
        let space = max_line_bytes.saturating_sub(out.len());
        let copy_len = len.min(space);
        out.extend_from_slice(&buf[..copy_len]);
        if copy_len < len {
            truncated = true;
        }
        reader.consume(len);
        consumed = consumed.saturating_add(len as u64);
    }
    if !truncated && out.last() == Some(&b'\r') {
        out.pop();
    }
    Ok(Some((consumed, truncated)))
}

fn decode_utf8_prefix(bytes: &[u8]) -> &str {
    match std::str::from_utf8(bytes) {
        Ok(s) => s,
        Err(err) => {
            let valid = err.valid_up_to();
            std::str::from_utf8(&bytes[..valid]).unwrap_or("")
        }
    }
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
    let mut search_from = 0;
    while let Some(pos) = line[search_from..].find(word) {
        let abs = search_from + pos;
        let before_ok = line[..abs]
            .chars()
            .next_back()
            .is_none_or(|c| !is_ident_char(c));
        let after_pos = abs + word.len();
        let after_ok = line[after_pos..]
            .chars()
            .next()
            .is_none_or(|c| !is_ident_char(c));
        if before_ok && after_ok {
            return true;
        }
        let step = line[abs..].chars().next().map_or(1, char::len_utf8);
        search_from = abs + step;
    }
    false
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn levenshtein_chars(
    a: &[char],
    b: &[char],
    prev: &mut Vec<usize>,
    curr: &mut Vec<usize>,
) -> usize {
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let cols = b.len() + 1;
    prev.clear();
    prev.extend(0..cols);
    curr.resize(cols, 0);
    for (i, ac) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, bc) in b.iter().enumerate() {
            let cost = usize::from(ac != bc);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(prev, curr);
    }
    prev[b.len()]
}

/// Standard Levenshtein distance for fuzzy symbol matching.
#[must_use]
pub fn levenshtein(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let mut prev = Vec::new();
    let mut curr = Vec::new();
    levenshtein_chars(&a_chars, &b_chars, &mut prev, &mut curr)
}
