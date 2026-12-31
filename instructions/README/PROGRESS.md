# PROGRESS — Living tracker (the AI builder MUST keep this updated)

> Update after every milestone and whenever something is learned. Be honest: mark what was **not** tested. Dates in ISO format.

**Current milestone:** M06 (ready to start; M05 DONE with gaps)
**Build mode:** AUTONOMOUS-BUILD (default; human may change)
**Last updated:** 2026-12-31

## Status legend
`TODO` · `IN PROGRESS` · `DONE` · `DONE (with gaps)` · `NEEDS HUMAN TEST` · `BLOCKED` · `DEFERRED`

## Milestones
| ID | Title | Status | Date | Notes / gaps |
|---|---|---|---|---|
| M00 | Workspace, config, logging, CI | DONE (with gaps) | 2026-11-29 | Linux build/fmt/clippy/tests pass; multi-OS CI & `cargo-deny` wired on GitHub (`rust-version = "1.91"`) |
| M01 | Provider layer + minimal agent loop | DONE (with gaps) | 2026-11-29 | Mock/local HTTP tests pass; redirects disabled, HTTPS/cap/EOF/cancel hardened; live Ollama/Cloud API test in `docs/MANUAL_TESTS.md` |
| M02 | Safety core v1 | DONE (with gaps) | 2026-11-29 | Linux suite (paths/permissions/cmdparse distinct adversarial cases/audit rotation #18+/process-tree) passes; Windows Job Objects (`CREATE_SUSPENDED`)/junctions & 60s `cargo-fuzz` in `docs/MANUAL_TESTS.md` |
| M03 | Local inference (managed engine) | DONE (with gaps) | 2026-12-13 | Fake-engine supervisor/provider, manifest/archive validators, private `0o600` key dir, bounded probes, GGUF 64 MiB/1M-array parser, SQLite registry v2, topology-aware memory math, grammar tool calling, and `doctor --gpu` pass; real GGUF pull/run, Vulkan/Metal GPU, Windows/macOS orphan tests, and `engines.json` release checksum pinning in `docs/MANUAL_TESTS.md` |
| M04 | Small-model quality | DONE (with gaps) | 2026-12-22 | `kodai-index` (SQLite WAL/mmap/rowid-FTS5, BLAKE3 incremental, `ProtectedPaths`/`.gitignore` watcher, 5 lazy feature-gated grammars), `kodai-edit` (scoped K4 compiler + 1,024-error multiset checks), `kodai-context` (deterministic `RepoMap`, `ContextBudget`, compaction, smart truncation), `kodai-verify` (K17 tiers 1–5, head+tail capture, env scrubbing, `--` separators + `rules/toolchains.toml`), `kodai-tools` (bounded & unified on `Workspace`), `kodai-core` (K3 dial v1, prompt families, sanitation, planner), `evals/kodaibench-mini/` T01–T10 + mock runner pass; real 7B baseline & 50k-file scale test in `docs/MANUAL_TESTS.md` |
| M05 | RAM Governor + Hibernate + memory CI | DONE (with gaps) | 2026-12-22 | `kodai-governor` (K1 state machine, hysteresis, `Wake`, auto-budget, bounded ring buffer, action executors), `kodai-engine::kv_cache` (K9 fail-closed LRU store + startup `enforce_budget()`, `/slots` save/restore client, `IdleUnloader`), `PromptBuilder` prefix discipline, `GovernorProbe`, `kodai eval mem` 20k-file gate (idle 6.65 MiB / peak 26.02 MiB / bin 11.82 MiB / 2.54s index), CI `memory` + `cargo tree` job; automatic per-turn KV save/restore + engine relaunch/idle-unload daemon + real 6k-token prefill benchmark remain pending |
| M06 | OS sandbox | TODO | | |
| M07 | UX / TUI / Blast-Radius / X-ray | TODO | | |
| M08 | Shadow Workspace + Run Contract | TODO | | |
| M09 | Routing / escalation / privacy | TODO | | |
| M10 | GPU Mesh + Model Exam | TODO | | |
| M11 | Ecosystem (MCP, LSP, plugins, lessons, docs) | TODO | | |
| M12 | Polish + 1.0 | TODO | | |
| M13 | Wave 2 Originals | TODO | | |

## Originals tracker
| ID | Name | Target milestone | Status |
|---|---|---|---|
| K1 | RAM Governor | M05 | IN PROGRESS |
| K2 | Model Exam | M10 | TODO |
| K3 | Scaffold Dial | M04 / M10 | IN PROGRESS |
| K4 | Structural Edit Compiler | M04 | DONE |
| K5 | Egress Ledger / Context Diet / Secret Tokenization | M09 | TODO |
| K6 | Escalation Briefs | M09 | TODO |
| K7 | Shadow Workspace | M08 | TODO |
| K8 | Flight Recorder | M12 | TODO |
| K9 | Hibernate (KV snapshots, idle unload) | M05 | IN PROGRESS |
| K10 | Universal GPU Mesh | M03 / M10 | IN PROGRESS |
| K11 | Blast-Radius Preview | M07 / M08 | TODO |
| K12 | Lesson Ledger | M11 | TODO |
| K13 | Run Contract | M08 | TODO |
| K14 | Offline Docs Pack | M11 | TODO |
| K15 | Power / thermal / battery | M12 | TODO |
| K16 | Portable Mode | M12 | TODO |
| K17 | Tiered verification | M04 | DONE |
| K18 | Token X-ray | M07 | TODO |
| K19 | `kodai doctor` | M00+ | IN PROGRESS |
| K20 | Reserved slot for community Originals | — | DEFERRED |
| K21 | Resource Arbiter | M13 | TODO |
| K22 | Trust Ladder | M13 | TODO |
| K23 | Scope Guard | M08 / M13 | TODO |
| K24 | LAN Mesh | M13 | TODO |
| K25 | Draft Pairing | M13 | TODO |
| K26 | Honeytokens & canaries | M13 | TODO |

## Measured numbers (fill in; never guess)
| Date | Commit | Idle RSS | Active RSS | Binary size | Cold start | Notes |
|---|---|---|---|---|---|---|
| 2026-11-29 | 991d517 | — | — | 1.5 MiB | — | M00 release build (`target/release/kodai`, Linux x86_64) |
| 2026-12-13 | — | 13.5 MiB | — | 6.3 MiB | — | M03 release build (`kodai --version` max RSS; includes bundled SQLite) |
| 2026-12-22 | f6c59a4+M04 | 13.30 MiB | 8 MiB | 11.77 MiB | 3.3 ms | M04 release build (5 tree-sitter grammars + FTS5 + `notify` + `blake3`; active RSS measured during `eval run --suite mini --model mock`; self-index 246 files = 2.10 MiB DB, no-op re-index 80.8 ms) |
| 2026-12-22 | f6c59a4+M05 | 6.65 MiB | 26.02 MiB | 11.82 MiB | — | M05 release build (`kodai eval mem --files 20000`; `sysinfo` RSS; generated 737 ms, indexed 20,000 files in 2,539 ms after query caching + 256-file batch transactions; `passed: true`) |

## Verified hardware (summary; details in `docs/MANUAL_TESTS.md` and GPU matrix)
| GPU / CPU | OS | Backend | Status |
|---|---|---|---|
| | | | |

## Plans (one per milestone, written before coding)
### Plan for M05
- **Files:** `kodai-governor` (`Cargo.toml`, `source.rs`, `state.rs`, `executor.rs`, `lib.rs`), `kodai-engine` (`kv_cache.rs`, re-export in `lib.rs`), `kodai-core` (`prompt.rs` `PromptParts`/`PromptBuilder` prefix discipline), `kodai-cli` (`doctor.rs` `GovernorProbe`, `eval_cmd.rs` / `mem_cmd.rs` cross-platform `kodai eval mem` harness), `.github/workflows/ci.yml` (`memory` + binary-size + `cargo tree` dependency budget job), `docs/MANUAL_TESTS.md`, `instructions/README/DECISIONS.md`.
- **Tests:** Table-driven Governor transitions, hysteresis anti-flapping, `Red -> Hibernate -> Green` restore sequence, bounded sample ring buffer, property test (`Green` emits no actions), `compute_auto_budget` math; fake HTTP `/slots/{id}?action=save|restore` KV snapshot save/restore/miss/LRU/unsupported tests + idle unload state tests; `PromptBuilder` byte-identical prefix stability across turns and sessions; real `kodai eval mem` run against generated repo.
- **Risks:** Real 6k-token prefill speedup benchmark requires a real GGUF model (tracked in `docs/MANUAL_TESTS.md`); RSS semantics differ across Windows/macOS/Linux (documented via `doctor` and `docs/MANUAL_TESTS.md`). Zero new external dependencies required.

### Plan for M04
- **Files:** `Cargo.toml` (add spec-listed `blake3`, `notify`, `proptest`, `tree-sitter`, feature-gated `tree-sitter-{rust,python,javascript,typescript,go}`), `rules/toolchains.toml`, `kodai-index` (SQLite WAL/mmap/FTS5 schema, `ignore`+`.kodaiignore` incremental indexer, `notify` debounced watcher, pause/throttle hook, lazy feature-gated grammars + `queries/<lang>/{symbols,imports}.scm`, query APIs), `kodai-edit` (K4 `EditIntent`, `compile()`, fuzzy symbol anchoring, indentation rebasing, CRLF/LF preservation, pre-flight re-parse, fallbacks, JSON schema, `similar` hunks), `kodai-context` (deterministic `RepoMap`, `ContextBudget`, deterministic/model compaction, smart truncation), `kodai-verify` (K17 `Verifier` trait, tiers 1–5, toolchain detection, test mapping, diagnostic trimming), `kodai-tools` (`read_symbol`, `read_range`, `search_symbols`, `find_references`, structural `edit` support), `kodai-core` (K3 `ScaffoldPolicy` v1, prompt families, output sanitation, planner + per-step fresh context executor + self-repair), `kodai-cli` (`index`, `map`, `eval run --suite mini`, `IndexProbe` in `doctor`), `evals/kodaibench-mini/` (T01–T10 fixtures + check scripts), `docs/benchmarks/baseline.md`, `docs/MANUAL_TESTS.md`, `instructions/README/DECISIONS.md`.
- **Tests:** Incremental index/delete/rename/gitignore/huge-file/FTS/watcher tests; deterministic `RepoMap` byte-stability, `ContextBudget` cap, compaction, smart truncation tests; `kodai-edit` per-language fixtures, `proptest` no-new-syntax-errors, CRLF/tabs/Python indent/ambiguous/fallback tests; `kodai-verify` ecosystem detection & diagnostic trimming tests; prompt-family sanitation & planner/executor `MockProvider` recovery tests; end-to-end `kodaibench-mini` runner test (mock deterministic + real model if present).
- **Risks:** `tree-sitter` grammar crates require C compiler (`cc`, already present) and network fetch for new crates; real 7B model evaluation depends on local weights or API credentials (fallback: deterministic mock baseline + manual test guide in `docs/MANUAL_TESTS.md`).

### Plan for M03
- **Files:** `Cargo.toml` (add `rusqlite` bundled + `getrandom` already in lockfile), `rules/gpu_doctor.toml`, `kodai-engine` (`manifest`, `installer`, `flags`, `hardware`, `supervisor`, `provider`, `tune`, `assets/engines.json`, `lib`), `kodai-models` (`gguf`, `memory`, `registry`, `pull`, `lib`), `kodai-providers` (`SseParser` / shared helpers if needed), `kodai-core` (`agent` grammar support, `prompt`), `kodai-cli` (`engine`, `models`, `tune`, `doctor --gpu`, `run --provider local`), `docs/MANUAL_TESTS.md`, `instructions/README/DECISIONS.md` (ADRs for archive unpacking & GGUF/SQLite choices).
- **Tests:** Engine manifest & checksum/zip-slip/resume-download tests (local `TcpListener` test server), `EngineFlags` verification against `llama-server --help`, supervisor lifecycle/crash/API-key/orphan-kill tests using a fake engine test binary, hardware device-list & `gpu_doctor.toml` rule tests, GGUF parser synthetic + corrupt/truncated bounds tests, §6.5 memory math & recommender tests, SQLite model registry & `gc` tests, `LocalEngineProvider` grammar + streaming tests.
- **Risks:** Real multi-GB HF model download and Vulkan/Metal/Windows/macOS GPU acceleration cannot run inside sandboxed Linux CI; mitigated by local mock HTTP server tests, system `llama-server --help` flag verification, and manual test procedures in `docs/MANUAL_TESTS.md`.

### Plan for M02
- **Files:** `Cargo.toml` (add `globset`, `libc` / `windows-sys` for process-tree), `rules/protected_paths.toml`, `rules/commands.toml`, `kodai-safety` (`paths`, `permissions`, `cmdparse`, `limits`, `redact`, `lib`), `kodai-sandbox` (`process_tree` for Unix `killpg` / Windows Job Objects), `kodai-ledger` (`audit`), `kodai-tools`, `kodai-core` (`agent`, `logging`), `kodai-cli` (`audit show/verify`, `stop`), `docs/sandbox-matrix.md`, `docs/UNSAFE_REGISTRY.md`, `fuzz/` targets.
- **Tests:** Path adversarial suite (symlinks, `..`, NUL, schemes, ADS, reserved names, trailing dots/spaces, case/Unicode, TOCTOU race), deterministic property tests for `resolve()`, 300+ command parser cases (bash/PowerShell/cmd) + 10k-input fuzz-smoke test, permission engine precedence/deny-wins/taint tests, audit tamper detection (bit-flip, line-delete, truncation), process-tree kill-switch test.
- **Risks:** Windows-specific APIs (Job Objects, junctions, ADS) cannot be executed on Linux host; mitigated with `#[cfg]` compilation checks, unit tests for Windows path syntax parsing, and manual test procedures in `docs/MANUAL_TESTS.md`.

### Plan for M01
- **Files:** `Cargo.toml` (M01 deps), `kodai-providers` (`types`, `sse`, `openai_compat`, `lib`), `kodai-testutil` (`MockProvider`), `kodai-tools` (`list_dir`, `read_file`, `search`, `edit`, `write_file`, `finish`), `kodai-shadow` (`checkpoint` git CLI + fallback snapshot store), `kodai-core` (`prompt`, `session`, `agent`), `kodai-cli` (`run`, `undo`, `session`, `doctor --providers`), `docs/MANUAL_TESTS.md`.
- **Tests:** SSE parser tests, `TcpListener` mock HTTP server tests (retry/backoff/429/cancel), `MockProvider` agent loop tests (happy path, repair, step limit, denial, cancel), edit tool whitespace/CRLF/error tests, git/non-git checkpoint & undo tests.
- **Risks:** Provider tool-call delta format differences; mitigated by normalizing in `openai_compat.rs` and supporting JSON-in-text fallback.

### Plan for M00
- **Files:** Workspace `Cargo.toml`, `clippy.toml`, `rustfmt.toml`, 19 crates under `crates/`, `kodai-core` (`paths`, `config`, `logging`), `kodai-cli` (`doctor`, `config`, `--version`), `.github/workflows/ci.yml`, `docs/ARCHITECTURE.md`, `docs/UNSAFE_REGISTRY.md`.
- **Tests:** `kodai --version` integration test, config precedence & safety-floor tests, `Paths` temp/env/portable tests, `doctor --json` parse test, log rotation cap test.
- **Risks:** Cross-platform CI not yet run on GitHub Actions until pushed; Windows `\\?\` canonicalization mitigated via `dunce`.

## Known gaps / tech debt
- **Full-repo audit & remediation completed (2026-12-31, ADR-030):** Fixed non-git undo skipped-file deletion, `EditTool`/`ReadFileTool`/`ReadSymbolTool` >256 KiB truncation, `VerifyTool` arg/path injection, `audit.jsonl` rotation #18 wrap-around, `Plan` mode sensitive-action bypass, `cmdparse` `env`/construct/fork-bomb/wrapper bypasses, `atomic_write` parent-symlink TOCTOU, `kodai-index` symlink/`ProtectedPaths` bypass + `rowid` FTS5 + `RETURNING id`, `kodai-edit` scoped rename + 1,024-error multiset checks, `kodai-engine` manifest/archive/key-file/pipe-deadlock fixes, `gguf.rs` 1M-array limit, `pull.rs` HTTPS/redirect/pre-rename SHA-256 checks, `kodai-providers` redirects/`data_lines`/`err_body`/`Debug`/HTTPS, `config.rs` TOML deep-merge & anti-hijack floor, `rust-version = "1.91"`, `fuzz/Cargo.toml` isolation, CI hardening, scripts, OSS files, and README/docs refresh.
- **Remaining pre-M06/M09/M10 gaps:** K1 (`GovernorExecutor` engine relaunch + adaptive background sampling) and K9 (automatic per-turn KV snapshot save/restore + `IdleUnloader` daemon lifecycle) remain partial (`IN PROGRESS`); `crates/kodai-engine/assets/engines.json` checksums remain `pending-release-pin` until pinned against official `ggml-org/llama.cpp` releases; Windows `CreateProcessW(CREATE_SUSPENDED)` Job Object assignment, OS keychain (`keychain:...`), `preview_before_send`, and native Anthropic/Gemini providers remain scheduled for M06/M09; `kodai eval mem` runs its 100 ms `sysinfo` sampler inside the same process rather than a separate harness process; Unicode NFC/NFD path normalization requires adding an approved crate (`unicode-normalization`) if desired later; `kodai-engine::installer` pre-validates archives before OS `tar`/`unzip` (pure-Rust `flate2`/`tar`/`zip` crates remain a future option).

## NEEDS HUMAN TEST list
- Live Ollama / LM Studio / llama.cpp server run (`M01-LIVE-01`) → `docs/MANUAL_TESTS.md`
- Live Cloud OpenAI-compatible API run (`M01-LIVE-02`) → `docs/MANUAL_TESTS.md`
- Windows Job Object, junctions, ADS, and 8.3 short names (`M02-WIN-01`) → `docs/MANUAL_TESTS.md`
- 60-second `cargo-fuzz` run on `cmdparse_fuzz` & `paths_fuzz` (`M02-FUZZ-01`) → `docs/MANUAL_TESTS.md`
- Real 3B–7B GGUF pull + offline `kodai run --provider local` on Linux/macOS/Windows (`M03-ENGINE-01`) → `docs/MANUAL_TESTS.md`
- Vulkan / Metal GPU acceleration & `kodai tune` benchmark matrix (`M03-GPU-01`) → `docs/MANUAL_TESTS.md`
- Managed sidecar orphan-process check on exit/interrupt (`M03-ORPHAN-01`) → `docs/MANUAL_TESTS.md`
- Pin real `engines.json` release checksums & test `kodai engine install` (`M03-MANIFEST-01`) → `docs/MANUAL_TESTS.md`
- Real 7B local model KodaiBench-mini run (`M04-EVAL-01`) → `docs/MANUAL_TESTS.md`
- 50k-file repo index memory & single-file incremental re-index timing (`M04-SCALE-01`) → `docs/MANUAL_TESTS.md`
- Real `llama-server` K9 KV snapshot prefill speedup on 6k-token prefix across Linux + 2nd OS (`M05-KV-01`) → `docs/MANUAL_TESTS.md`
