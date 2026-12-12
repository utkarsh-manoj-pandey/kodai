# PROGRESS — Living tracker (the AI builder MUST keep this updated)

> Update after every milestone and whenever something is learned. Be honest: mark what was **not** tested. Dates in ISO format.

**Current milestone:** M04 (ready to start; M03 DONE with gaps)
**Build mode:** AUTONOMOUS-BUILD (default; human may change)
**Last updated:** 2026-12-13

## Status legend
`TODO` · `IN PROGRESS` · `DONE` · `DONE (with gaps)` · `NEEDS HUMAN TEST` · `BLOCKED` · `DEFERRED`

## Milestones
| ID | Title | Status | Date | Notes / gaps |
|---|---|---|---|---|
| M00 | Workspace, config, logging, CI | DONE (with gaps) | 2026-11-29 | Linux build/fmt/clippy/tests pass; multi-OS CI & `cargo deny` pending GitHub push |
| M01 | Provider layer + minimal agent loop | DONE (with gaps) | 2026-11-29 | Mock/local HTTP tests pass; live Ollama/Cloud API test in `docs/MANUAL_TESTS.md` |
| M02 | Safety core v1 | DONE (with gaps) | 2026-11-29 | Linux suite (paths/permissions/cmdparse 300+/10k fuzz-smoke/audit/process-tree) passes; Windows Job Objects/junctions & 60s `cargo-fuzz` in `docs/MANUAL_TESTS.md` |
| M03 | Local inference (managed engine) | DONE (with gaps) | 2026-12-13 | Fake-engine supervisor/provider, manifest/zip-slip/resume, `llama-server --help` flag check, GGUF parser, SQLite registry, memory math, grammar tool calling, and `doctor --gpu` pass; real GGUF pull/run, Vulkan/Metal GPU, Windows/macOS orphan tests, and `engines.json` release checksum pinning in `docs/MANUAL_TESTS.md` |
| M04 | Small-model quality | TODO | | |
| M05 | RAM Governor + Hibernate + memory CI | TODO | | |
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
| K1 | RAM Governor | M05 | TODO |
| K2 | Model Exam | M10 | TODO |
| K3 | Scaffold Dial | M04 / M10 | TODO |
| K4 | Structural Edit Compiler | M04 | TODO |
| K5 | Egress Ledger / Context Diet / Secret Tokenization | M09 | TODO |
| K6 | Escalation Briefs | M09 | TODO |
| K7 | Shadow Workspace | M08 | TODO |
| K8 | Flight Recorder | M12 | TODO |
| K9 | Hibernate (KV snapshots, idle unload) | M05 | TODO |
| K10 | Universal GPU Mesh | M03 / M10 | IN PROGRESS |
| K11 | Blast-Radius Preview | M07 / M08 | TODO |
| K12 | Lesson Ledger | M11 | TODO |
| K13 | Run Contract | M08 | TODO |
| K14 | Offline Docs Pack | M11 | TODO |
| K15 | Power / thermal / battery | M12 | TODO |
| K16 | Portable Mode | M12 | TODO |
| K17 | Tiered verification | M04 | TODO |
| K18 | Token X-ray | M07 | TODO |
| K19 | `kodai doctor` | M00+ | IN PROGRESS |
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

## Verified hardware (summary; details in `docs/MANUAL_TESTS.md` and GPU matrix)
| GPU / CPU | OS | Backend | Status |
|---|---|---|---|
| | | | |

## Plans (one per milestone, written before coding)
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
_(List anything deferred with a reason and a target milestone.)_

## NEEDS HUMAN TEST list
- Live Ollama / LM Studio / llama.cpp server run (`M01-LIVE-01`) → `docs/MANUAL_TESTS.md`
- Live Cloud OpenAI-compatible API run (`M01-LIVE-02`) → `docs/MANUAL_TESTS.md`
- Windows Job Object, junctions, ADS, and 8.3 short names (`M02-WIN-01`) → `docs/MANUAL_TESTS.md`
- 60-second `cargo-fuzz` run on `cmdparse_fuzz` & `paths_fuzz` (`M02-FUZZ-01`) → `docs/MANUAL_TESTS.md`
- Real 3B–7B GGUF pull + offline `kodai run --provider local` on Linux/macOS/Windows (`M03-ENGINE-01`) → `docs/MANUAL_TESTS.md`
- Vulkan / Metal GPU acceleration & `kodai tune` benchmark matrix (`M03-GPU-01`) → `docs/MANUAL_TESTS.md`
- Managed sidecar orphan-process check on exit/interrupt (`M03-ORPHAN-01`) → `docs/MANUAL_TESTS.md`
- Pin real `engines.json` release checksums & test `kodai engine install` (`M03-MANIFEST-01`) → `docs/MANUAL_TESTS.md`
