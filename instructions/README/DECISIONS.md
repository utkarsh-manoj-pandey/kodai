# DECISIONS — Architecture Decision Records (ADRs)

> Format: **ADR-NNN: Title** — Status (Accepted/Superseded) — Date. Context → Decision → Consequences. Add new ADRs at the bottom; never rewrite history (supersede instead).

---

## ADR-001: Rust core, Python optional and out-of-process — Accepted
**Context.** Low RAM, single binary, cross-platform packaging; embedded Python adds tens of MB and Windows packaging pain.
**Decision.** Core in Rust. Python only for plugins, eval harness, experiments, via MCP/JSON-RPC over stdio, never required.
**Consequences.** Smaller/faster core; two ecosystems to document; plugin boundary needs sandboxing (M06/M11).

## ADR-002: Local inference via managed sidecar engine (llama.cpp first) — Accepted
**Context.** Writing an inference engine is out of scope; need multi-backend GPU support, crash isolation, clean unload.
**Decision.** Run llama.cpp (server) as a child process managed by `kodai-engine`; pin version; prebuilt assets verified by SHA-256; embedded mode may come later behind a feature flag.
**Consequences.** Process-level isolation and hot failover; need `EngineFlags` adapter and version pinning; IPC over loopback with per-launch API key.

## ADR-003: Vulkan as universal GPU fallback; native backends preferred when faster — Accepted
**Context.** "Any GPU" requires a vendor-neutral path.
**Decision.** Backend ranking by measured speed (`kodai tune`), default preference native (CUDA/Metal/HIP/SYCL) → Vulkan → CPU; CPU always available.
**Consequences.** Need per-machine benchmarks and driver fingerprinting; honest UI labeling.

## ADR-004: MIT license — Accepted
**Context.** Open-source on GitHub, permissive.
**Decision.** MIT for Kodai code. Third-party components keep their licenses (`THIRD_PARTY_LICENSES.md`). Model weights and doc packs are never bundled without license check.

## ADR-005: SQLite for index and state — Accepted
**Context.** Low-RAM structured storage with FTS and mmap.
**Decision.** `rusqlite` with bundled SQLite (FTS5), WAL mode, mmap, small caches.
**Consequences.** Binary size increase (bundled SQLite) is accepted; vector search is optional/off by default.

## ADR-006: No telemetry — Accepted
**Decision.** Kodai makes no analytics/crash-report network calls. Only user-configured providers, user-initiated downloads, and (opt-in) update checks.

## ADR-007: Argv-based process spawning, never shell strings from untrusted parts — Accepted
**Decision.** Internal tools spawn processes via argv. When the *agent* requests a shell command string, it is parsed structurally (M02) and executed under the sandbox; unparseable → ask.

## ADR-008: Safety enforced in code/OS, not prompts — Accepted
**Decision.** Permissions, budgets, path confinement, taint tracking, and sandboxing are runtime-enforced. Prompts only *describe* rules.

## ADR-009: Git via CLI (argv) first, library later if justified — Accepted (revisit in M01)
**Context.** `gix`/`git2` add size and build complexity; git CLI is ubiquitous among developers.
**Decision.** Use the `git` CLI for checkpoints/diffs in M01; degrade to a content-addressed snapshot store when git is absent.
**Consequences.** Requires `git` on PATH for git features; doctor probe reports.

## ADR-010: Hash-chained append-only audit log — Accepted
**Decision.** `hash = blake3(prev_hash || canonical_json(event))`; `kodai audit verify` detects tampering/truncation.

## ADR-011: Project config can only tighten safety settings — Accepted
**Decision.** Safety floor from global config; project-level (repo) config may add restrictions, not remove them, without explicit user approval.

## ADR-012: Honest capability reporting for sandbox and GPU — Accepted
**Decision.** `capability_report()` and `doctor` state exactly what is enforced/accelerated; UI never implies stronger guarantees than provided.

## ADR-013: Strip Windows `\\?\` verbatim prefixes via `dunce` — Accepted — 2026-11-29
**Context.** `std::fs::canonicalize` on Windows returns `\\?\` verbatim paths that break downstream tools and user-facing displays.
**Decision.** Use `dunce::canonicalize` in `kodai_core::paths::Paths::canonicalize_clean` to normalize paths consistently across Windows, macOS, and Linux.
**Consequences.** Minimal dependency (`dunce` 1.0, MIT/Apache-2.0); clean path display and comparison on all Tier-1 OSes.

## ADR-014: Bounded custom SSE parser in `kodai-providers` — Accepted — 2026-11-29
**Context.** OpenAI-compatible streaming requires handling chunk boundaries, multi-line `data:`, keep-alive comments, and `[DONE]` without unbounded buffering.
**Decision.** Implement `SseParser` in `kodai-providers` with a strict `MAX_SSE_BUFFER_BYTES` (1 MiB) cap instead of adding an external SSE dependency.
**Consequences.** Zero extra dependencies, deterministic memory cap, and full unit-test coverage of malformed/chunked frames.

## ADR-015: Conservative `chars / 3.5` approximate token estimator — Accepted — 2026-11-29
**Context.** Many OpenAI-compatible endpoints do not expose a pre-flight tokenizer endpoint.
**Decision.** Implement `estimate_tokens(text)` as `ceil(chars / 3.5)` returning `TokenCount { tokens, approximate: true }` behind `LlmProvider::count_tokens`.
**Consequences.** Fast, zero-RAM, zero-dependency estimation that errs slightly conservative for code; providers with native tokenizers can override `count_tokens` later.

## ADR-016: Pure-Rust structural command parser over `tree-sitter-bash` — Accepted — 2026-11-29
**Context.** `kodai-safety::cmdparse` needs structural parsing for bash/sh/zsh plus conservative PowerShell/cmd.exe tokenization without requiring a C toolchain on Windows/macOS/musl or inflating binary size.
**Decision.** Implement a pure-Rust recursive-descent POSIX/bash lexer and parser alongside conservative PowerShell and cmd.exe tokenizers, escalating `Low`-confidence or unparseable syntax to `Ask`.
**Consequences.** Zero C dependencies, deterministic memory, easy fuzzing; exotic bash syntax falls back safely to `Ask`.

## ADR-017: Taint decay only on explicit user confirmation — Accepted — 2026-11-29
**Context.** Untrusted external content (`web:...`, `mcp:...`, external files) may carry prompt injections.
**Decision.** `TaintState` forces all sensitive action classes (`Network`, `ShellSideEffect`, `WriteOutsidePlan`, `SecretRead`) to `Ask` regardless of `Allow` rules, and clears only on `TaintState::clear_on_user_confirmation()`.
**Consequences.** Prevents silent taint laundering across automatic steps; users confirm once to clear taint.

## ADR-018: SHA-256 (`sha2`) for audit hash chain and project approvals — Accepted — 2026-11-29
**Context.** `kodai-ledger::audit` and `kodai-safety::permissions` require collision-resistant hash chaining without adding new external crates in offline/minimal-dep builds.
**Decision.** Use `sha2::Sha256` (already in workspace `Cargo.toml`) for `audit.jsonl` record chaining (`sha256(prev_hash || canonical_json)`) and `.kodai/approvals.toml` integrity hashes (superseding BLAKE3 in ADR-010).
**Consequences.** Zero new dependencies and reproducible offline builds; `kodai audit verify` detects bit flips, line deletions, and truncation.

## ADR-019: Pre-validated OS archive extraction (`tar`/`unzip`) for engine assets — Accepted — 2026-12-13
**Context.** `kodai-engine` needs to unpack `.tar.gz`, `.tar`, and `.zip` prebuilt `llama.cpp` archives with strict zip-slip and symlink-escape protection without adding unlisted third-party compression crates.
**Decision.** Inspect `.zip` Local/Central Directory headers and `.tar` headers in pure Rust (and `tar -tvf`/`unzip -Z -l` listings for `.tar.gz`) to reject `..`, absolute paths, Windows drive prefixes, backslashes, NUL bytes, and symlinks/hardlinks *before* invoking OS `tar`/`unzip` into a staging directory.
**Consequences.** Zero new unlisted dependencies and minimal binary size growth; requires `tar` (and `unzip` for `.zip` on Linux) on PATH, easily swappable behind `kodai_engine::installer::unpack_archive` if pure-Rust crates (`flate2`/`tar`/`zip`) are added later.

## ADR-020: Pin `EngineFlags` to verified `llama-server` `b12110` CLI surface — Accepted — 2026-12-13
**Context.** `llama.cpp` server flags evolve across releases; hard-coding unverified flags risks silent startup failures.
**Decision.** Pin `EngineFlags` to flags verified directly against `llama-server --help` (`0.9.0-dev` build `b12110`: `--model`, `--host`, `--port`, `--api-key`, `--ctx-size`, `--n-gpu-layers`, `--cache-type-k`, `--cache-type-v`, `--threads`, `--batch-size`, `--device`, `--list-devices`, `--load-mode`, `--cache-prompt`, `--slot-save-path`, `--jinja`, `--parallel`, `--offline`, `--no-webui`) and verify them at runtime in `kodai doctor` (`EngineProbe`).
**Consequences.** Flag drift is detected immediately by `kodai doctor` and unit tests; embedded `engines.json` leaves unverified remote asset checksums as `pending-release-pin` until pinned by a release build, while allowing `KODAI_ENGINE_MANIFEST` overrides and system `llama-server` fallback.

## ADR-021: Bounded pure-Rust GGUF reader + `rusqlite` bundled global model DB — Accepted — 2026-12-13
**Context.** `kodai-models` must inspect untrusted `.gguf` metadata without loading weights or risking OOM on malformed headers, and persist model records in SQLite (`16_data_model.md`).
**Decision.** Implement a streaming pure-Rust GGUF v1–v3 parser capped at `MAX_HEADER_BYTES` (16 MiB), `MAX_KV_ENTRIES` (16,384), `MAX_STRING_BYTES` (1 MiB), and `MAX_ARRAY_LEN` (65,536), paired with `rusqlite` (0.40, `bundled` feature, WAL mode, `PRAGMA cache_size = -2000`) for `<data>/kodai.db`.
**Consequences.** Corrupt/malicious GGUFs fail fast with minimal memory allocation, and `kodai.db` stays small (~2 MiB cache) across all Tier-1 OSes; release binary size increases to ~6.3 MiB due to bundled SQLite (accepted in ADR-005).

## ADR-022: Feature-gated tree-sitter grammar set (5 Tier-1 defaults) — Accepted — 2026-12-22
**Context.** M04 requires tree-sitter symbol/import extraction (`kodai-index`) and pre-flight AST re-parsing (`kodai-edit`) while keeping binary size below §12.1's 25 MB stripped target.
**Decision.** Feature-gate each grammar in `kodai-index` (`lang-rust`, `lang-python`, `lang-js`, `lang-ts`, `lang-go`), enabling these 5 by default to match KodaiBench-mini T01–T10, with bundled `.scm` query files under `crates/kodai-index/queries/<lang>/` and lazy `OnceLock` initialization so unused grammars stay unloaded at runtime.
**Consequences.** `kodai` release binary grows from 6.3 MiB (M03) to 11.77 MiB (12,346,504 bytes, still < 25 MB target) with all 5 grammars compiled; `--no-default-features` compiles cleanly for minimal builds. Additional grammars (Java/C/C++) can be added later behind opt-in features without changing the default binary size.

## ADR-023: Reuse conservative `chars / 3.5` tokenizer estimator in `kodai-context` — Accepted — 2026-12-22
**Context.** `ContextBudget`, `RepoMap`, and compaction need fast, zero-RAM token accounting without bundling tokenizer weights or extra crates.
**Decision.** Reuse `kodai_providers::estimate_tokens` (`ceil(chars / 3.5)`, ADR-015) across `kodai-context` and trim with a conservative ~3 chars/token inverse when capping sections.
**Consequences.** Zero extra dependencies or RAM overhead; slightly over-estimates token usage on prose/code, preventing silent context overflows on small local models.

## ADR-024: Deterministic integer-scored RepoMap ranking (PageRank + proximity + keywords) — Accepted — 2026-12-22
**Context.** K9 KV prefix caching requires byte-identical `RepoMap::render()` outputs for the same DB state and focus.
**Decision.** Rank files using fixed-iteration (8-pass) PageRank over resolved import edges quantized to integers (`0..1000`), plus additive weights for focus files (`+5000`), recently touched (`+3000`), one-hop import neighbors (`+1500`), goal keyword path hits (`+1000`), and symbol hits (`+600`), with strict lexicographical tie-breaking on `(score DESC, path ASC, start_line ASC, name ASC)`. Render selected files in sorted path order.
**Consequences.** Byte-identical output guaranteed across runs and platforms, eliminating prefix-cache thrashing; tuning weights later against real KodaiBench-mini runs requires no schema change.

## ADR-025: M04 spec-listed utility crates (`blake3`, `notify`, `proptest`) — Accepted — 2026-12-22
**Context.** M04 calls for fast file hashing, debounced cross-platform file watching, and property-based edit-compiler tests; all three crates are listed in `22_repo_layout.md`.
**Decision.** Add `blake3 = "1.8"` (CC0-1.0/Apache-2.0), `notify = "8"` (CC0-1.0, wrapped with a bounded `tokio::sync::mpsc` debounce loop instead of adding `notify-debouncer-mini`), and dev-only `proptest = "1"` (MIT/Apache-2.0). Reuse bundled `rusqlite` `0.41` (already compiles with `-DSQLITE_ENABLE_FTS5`).
**Consequences.** All licenses comply with `deny.toml`; bounded watcher queue prevents unbounded memory growth during file-event bursts.

## ADR-026: Pure `kodai-governor` state machine with bounded ring buffer & `sysinfo` fallback — Accepted — 2026-12-22
**Context.** K1 RAM Governor needs deterministic, testable pressure transitions across Tier-1 OSes without introducing circular dependencies or unbounded telemetry buffers.
**Decision.** Implement `Governor<S: MemorySource>` purely in `kodai-governor` with hysteresis (10% margin, 3 calm samples to step down), adaptive intervals (2 s Green/Yellow, 500 ms Orange/Red), a fixed 60-sample `VecDeque` ring buffer, and `GovernorExecutor` sink trait. `SysinfoMemorySource` degrades honestly to system-available-only mode when per-process RSS is unavailable.
**Consequences.** Zero new dependencies; `kodai doctor` reports `ram_governor` auto-budget and RSS mode; property tests prove `Green` never emits mitigation actions.

## ADR-027: K9 KV snapshots via `llama-server` `/slots/{id}?action=save|restore` — Accepted — 2026-12-22
**Context.** `--slot-save-path` and `--slots` were verified directly against `llama-server --help` (build `b12110`).
**Decision.** Implement `LlamaSlotKvSnapshot` backed by `KvCacheStore` (`<cache>/kv/`, SHA-256 `SnapshotKey` filenames, `kv_index.json` LRU eviction capped by `max_disk_bytes`). Engines returning HTTP 404/405/501 degrade cleanly to `Ok(false)`. Pair with `IdleUnloader` and `PromptBuilder` (`stable_prefix` / `volatile_tail` split).
**Consequences.** Prefix-stable prompts stay byte-identical across turns; disk growth is hard-capped; engines without slot persistence remain functional.

## ADR-028: Cached tree-sitter queries, 256-file batched SQLite upserts, and stem-indexed import resolution — Accepted — 2026-12-22
**Context.** Running the real M05 20,000-file memory regression gate exposed severe indexing latency (> 150 s) caused by per-file SQLite WAL transactions, repeated `Query::new` compilations (40,000×), and $O(N \cdot E)$ import resolution.
**Decision.** Cache compiled `tree_sitter::Query` objects lazily per language via `OnceLock`, flush `index_workspace` in bounded 256-file transactions (`upsert_batch`, skipping deletes for newly inserted files), and index file stems in a `HashMap` inside `resolve_imports`.
**Consequences.** 20,000-file synthetic repo indexing dropped from > 150 s to **2.54 s** with **26.02 MiB** peak RSS.

## ADR-029: Pre-M06 hardening — unified safety boundary, `--api-key-file`, and live M02/M04/M05 wiring — Accepted — 2026-12-30
**Context.** Full-repo audit before M06 surfaced disconnected M02/M04/M05 subsystems, `kodai-tools` duplicating weaker path checks, gitignored-file deletion risk in `kodai undo`, `--api-key` argv exposure, `cmdparse` newline/wrapper bypasses, unified-memory double counting, TSX query-cache aliasing, and stale root docs.
**Decision.** Route all `kodai-tools` FS operations through `kodai_safety::Workspace`, pass sidecar keys via `0600` `--api-key-file`, preserve gitignored files via `git ls-files --cached --others --exclude-standard` in `kodai undo`, wire `PromptBuilder`/`RepoMap`/`ScaffoldPolicy`/compaction/`Budget`+`Usage`/`Governor`/`load_project_approvals`/`KillSwitch` into `kodai-core` and `kodai-cli`, keep `rust-toolchain.toml` on `stable` (matching `ci.yml` and local `rustc 1.98.1` without forcing duplicate downloads), and use `audit.anchor.json` when capping rotated audit files.
**Consequences.** Zero new external dependencies; M02/M04/M05 controls are now enforced on the live execution path prior to M06 OS sandboxing.

## ADR-030: Full-repo audit remediation — zero new external deps, deep-merged config floor, fail-loud audit, MSRV 1.91 — Accepted — 2026-12-31
**Context.** An exhaustive line-by-line audit of commit `fd352d5` across all 19 crates, rules, fuzz targets, CI, scripts, eval fixtures, and docs surfaced data-loss bugs (non-git undo deleting >16 MiB skipped files, `EditTool` >256 KiB truncation, audit rotation #18 wrap-around), security bypasses (`VerifyTool` arg/path injection, `Plan` mode allowing sensitive non-mutating actions, `cmdparse` `env`/`inner_parsed.constructs`, `atomic_write` parent symlinks, `kodai-index` symlink/`ProtectedPaths` leak, `kodai-engine` manifest/archive/key-file risks, `kodai-providers` redirects/`data_lines`), real-world blockers (`gguf.rs` 65k array limit, `merge_with_safety_floor` wiping global tables, `rust-version = "1.89"` broken by `Cargo.lock` 1.91, broken `fuzz/Cargo.toml`), and stale tracker/OSS claims.
**Decision.** Fix all P0–P3 findings using only existing workspace dependencies + stdlib/OS primitives (no unlisted external crates added): deep-merge `global`+`project` TOML tables before enforcing safety/anti-hijack floors; require explicit `routing.allow_cloud_fallback` (default `false`) before Governor emits `CloudFallback`; add `GovAction::Wake` and fail-closed `KvCacheStore::enforce_budget()`; bump `rust-version = "1.91"` to match actual `Cargo.lock`; isolate `fuzz/Cargo.toml` with `[workspace]` + root `exclude = ["fuzz"]`; mark K1/K9 honestly as `IN PROGRESS` and add reserved slot `K20` to progress trackers.
**Consequences.** Zero new external dependencies; M00–M05 bugs and bypasses are closed before starting M06 OS sandboxing. Deferred external-dep upgrades (pure-Rust `flate2`/`tar`/`zip` for engine archive unpacking and `unicode-normalization` for NFC/NFD paths) remain documented in `PROGRESS.md`.

---

## Template
```
## ADR-NNN: <Title> — <Status>
**Context.** …
**Decision.** …
**Consequences.** …
**Alternatives considered.** …
```
