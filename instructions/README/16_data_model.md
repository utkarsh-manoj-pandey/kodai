# 16. Data model

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

Storage: one SQLite database per workspace (`.kodai/index.db`, gitignored by default) plus a global DB for models/engines/exam profiles. Flight records are separate compressed files.

```sql
-- Repo index
CREATE TABLE files (
  id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL,
  lang TEXT, size INTEGER, mtime INTEGER, hash BLOB NOT NULL, indexed_at INTEGER
);
CREATE TABLE symbols (
  id INTEGER PRIMARY KEY, file_id INTEGER REFERENCES files(id) ON DELETE CASCADE,
  name TEXT NOT NULL, kind TEXT NOT NULL, signature TEXT,
  start_line INTEGER, end_line INTEGER, parent_id INTEGER
);
CREATE TABLE imports (file_id INTEGER, target TEXT, resolved_file_id INTEGER);
CREATE VIRTUAL TABLE fts_files USING fts5(path, content, tokenize='unicode61');

-- Sessions & events (flight recorder index; bulk data lives in zstd files)
CREATE TABLE sessions (
  id TEXT PRIMARY KEY, started_at INTEGER, ended_at INTEGER,
  goal TEXT, mode TEXT, contract_json TEXT, outcome TEXT, receipt_json TEXT
);
CREATE TABLE events (
  id INTEGER PRIMARY KEY, session_id TEXT REFERENCES sessions(id),
  ts INTEGER, kind TEXT, payload_ref TEXT, prev_hash BLOB, hash BLOB   -- hash-chained
);
CREATE TABLE checkpoints (
  id TEXT PRIMARY KEY, session_id TEXT, created_at INTEGER,
  git_ref TEXT, note TEXT, shadow_path TEXT
);

-- Learning & knowledge
CREATE TABLE lessons (
  id INTEGER PRIMARY KEY, scope TEXT, text TEXT NOT NULL, created_at INTEGER,
  source TEXT, pinned INTEGER DEFAULT 0, hits INTEGER DEFAULT 0
);

-- Models, engines, exams (global DB)
CREATE TABLE models (
  id TEXT PRIMARY KEY, path TEXT, sha256 BLOB, quant TEXT, size_bytes INTEGER,
  family TEXT, ctx_advertised INTEGER, last_used INTEGER
);
CREATE TABLE exam_results (
  model_id TEXT, backend TEXT, machine_class TEXT, exam_version INTEGER,
  profile_json TEXT, created_at INTEGER, PRIMARY KEY (model_id, backend, machine_class, exam_version)
);

-- Egress ledger
CREATE TABLE egress (
  id INTEGER PRIMARY KEY, ts INTEGER, provider TEXT, endpoint TEXT,
  tokens_in INTEGER, tokens_out INTEGER, cost_usd REAL,
  payload_hash BLOB, redactions INTEGER, preview_ref TEXT
);
```
