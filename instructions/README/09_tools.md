# 9. Tools

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

All tools declare a **JSON schema**, a **risk class**, and are subject to the Permission Engine (Section 10.2). Tool results are untrusted data (Section 10.5).

| Tool | Purpose | Notes |
|---|---|---|
| `list_dir`, `glob` | Explore | Gitignore-aware. |
| `read_file`, `read_symbol`, `read_range` | Read | Range-limited by default; size caps. |
| `search` (ripgrep-class), `search_symbols` | Find | Fast, low-memory, streaming. |
| `edit` (Edit Intents / search-replace / diff) | Modify code | Via the Edit Compiler (K4); read-before-write enforced. |
| `write_file` / `create_file` | New files | Confined to workspace; protected-path checks. |
| `delete` / `move` | Destructive | Always checkpointed; usually "ask". |
| `shell` | Run commands | PTY-capable, sandboxed, timeouts, output caps. |
| `git` | status/diff/commit/branch/undo | Auto-checkpoints; never force-pushes without explicit approval. |
| `run_tests`, `build`, `lint`, `typecheck` | Verify | Toolchain auto-detection (cargo, npm/pnpm/yarn, pytest, go, mvn/gradle, make, cmake, dotnet…). |
| `lsp_*` | diagnostics, definition, references, rename, hover | Spawn language servers lazily; kill when idle (RAM). |
| `docs_search` | Offline docs (K14) | Optional. |
| `web_fetch`, `web_search` | Internet | **Off by default**; disabled in local-only mode; results treated as untrusted. |
| `mcp_*` | Tools from MCP servers | Trust prompt on first use; per-server permissions. |
| `ask_user` | Clarify | Used sparingly; supports multiple-choice. |
| `spawn_subagent` | Parallel/isolated subtask | **Capped** (default 1 to 2) because it costs RAM. |

**Rules of engagement for tools**
- **Read-before-write:** a file must have been read in this session (or created by the agent) and unchanged on disk since, else the edit is rejected with "file changed externally."
- **Atomic writes:** write to temp, fsync, rename; preserve permissions/line endings/BOM/encoding.
- **No silent mass edits:** a file-change-count budget applies (K13).
