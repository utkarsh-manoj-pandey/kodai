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

---

## Template
```
## ADR-NNN: <Title> — <Status>
**Context.** …
**Decision.** …
**Consequences.** …
**Alternatives considered.** …
```
