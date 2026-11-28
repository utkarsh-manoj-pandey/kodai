# 8. Context and memory management

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

### 8.1 Context budgeting

The context manager allocates a **token budget per section**; no section may exceed its cap:

| Section | Typical share |
|---|---|
| System prompt + tool specs | fixed, minimal, prefix-stable (K9) |
| Project instructions (`KODAI.md`) | capped |
| Lesson Ledger (K12) | small cap |
| Repo map | capped, relevance-ranked |
| Retrieved snippets | main variable budget |
| Conversation history (compacted) | capped |
| Tool outputs | capped, truncated smartly |
| Reserve for model output | always reserved |

### 8.2 Repo map

- Tree-sitter extracts **symbols and signatures** (functions, classes, types, exports) per file.
- Rank by relevance to the current goal (keyword match, recently touched files, import-graph proximity, optional PageRank-style centrality).
- Emit a compact tree with signatures only; expand specific symbols on demand (tool: `read_symbol`).

### 8.3 Index

- **SQLite** (WAL mode, memory-mapped, lazy-loaded) with file hashes, symbols, imports, and FTS5 for text.
- **Incremental updates** driven by file hashes plus a file watcher (`notify`), debounced.
- Respect `.gitignore` and a `.kodaiignore`.
- Indexing is **pausable** and throttled under memory pressure (K1).
- Embedding/vector search is **optional and off by default** (RAM cost). Keyword + symbol + import-graph retrieval goes a long way.

### 8.4 Compaction

- Summarize old turns into short "memory notes"; drop stale tool outputs while keeping their one-line results.
- Keep **decisions, constraints, and unresolved errors**; drop chatter.
- Compaction can use the same small model; strong summaries are not required, only faithful ones.
- Always preserve the **original goal and Run Contract** verbatim.

### 8.5 Output handling

- Stream large files and command output; never load an entire large file just to show a slice.
- Smart truncation: keep head, tail, and error-bearing regions; mark omissions explicitly (`… 4,312 lines omitted …`).
