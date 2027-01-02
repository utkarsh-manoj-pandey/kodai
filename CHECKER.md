# CHECKER.md — Kodai Spec Compliance & Progress Report

> **Auto-maintained by [`scripts/update_checker.py`](scripts/update_checker.py)** against [`instructions/README/`](instructions/README/00_START_HERE.md).
> This file is updated after every milestone completion and before/during every repository update.

## Executive Summary

- **Last Checked:** 2027-01-02 14:02 UTC
- **Git Branch / Commit:** `main` @ `c329064` (uncommitted changes: 0)
- **Current Milestone:** M06 (ready to start; M05 DONE with gaps)
- **Milestones Completed:** 6 / 14 (0 full, 6 with gaps)
- **Kodai Originals Completed:** 2 / 26

---

## 1. Non-Negotiable Rules & Spec Compliance

| Rule / Spec Requirement | Source | Status | Verification Detail |
|---|---|---|---|
| Root repo files & CI workflow | `22_repo_layout.md` | **PASS** | All 17/17 root repo files present |
| All 19 workspace crates present | `22_repo_layout.md` | **PASS** | All 19/19 crates present |
| `#![forbid(unsafe_code)]` policy | `21_ai_builder_rules.md` | **PASS** | Verified across 19 crate(s) (all src/**/*.rs scanned) |
| No `.unwrap()` in non-test code | `21_ai_builder_rules.md` | **PASS** | 0 .unwrap() calls in non-test code |
| No `dirs::`/`directories::` outside `Paths` | `M00_workspace_and_ci.md` | **PASS** | No direct directories::/dirs::/dirs_next:: usage outside kodai-core/src/paths.rs |
| MIT License & No Telemetry | `00_START_HERE.md §1` | **PASS** | MIT LICENSE present; 0 telemetry crate/API hits across 21 manifests |

---

## 2. Milestone Progress Report (`instructions/README/PROGRESS.md`)

| ID | Title | Status | Date | Notes / Gaps |
|---|---|---|---|---|
| M00 | Workspace, config, logging, CI | DONE (with gaps) | 2026-11-29 | Linux build/fmt/clippy/tests pass; multi-OS CI & `cargo-deny` wired on GitHub (`rust-version = "1.91"`) |
| M01 | Provider layer + minimal agent loop | DONE (with gaps) | 2026-11-29 | Mock/local HTTP tests pass; redirects disabled, HTTPS/cap/EOF/cancel hardened; live Ollama/Cloud API test in `docs/MANUAL_TESTS.md` |
| M02 | Safety core v1 | DONE (with gaps) | 2026-11-29 | Linux suite (paths/permissions/cmdparse distinct adversarial cases/audit rotation #18+/process-tree) passes; Windows Job Objects (`CREATE_SUSPENDED`)/junctions & 60s `cargo-fuzz` in `docs/MANUAL_TESTS.md` |
| M03 | Local inference (managed engine) | DONE (with gaps) | 2026-12-13 | Fake-engine supervisor/provider, manifest/archive validators, private `0o600` key dir, bounded probes, GGUF 64 MiB/1M-array parser, SQLite registry v2, topology-aware memory math, grammar tool calling, and `doctor --gpu` pass; real GGUF pull/run, Vulkan/Metal GPU, Windows/macOS orphan tests, and `engines.json` release checksum pinning in `docs/MANUAL_TESTS.md` |
| M04 | Small-model quality | DONE (with gaps) | 2026-12-22 | `kodai-index` (SQLite WAL/mmap/rowid-FTS5, BLAKE3 incremental, `ProtectedPaths`/`.gitignore` watcher, 5 lazy feature-gated grammars), `kodai-edit` (scoped K4 compiler + 1,024-error multiset checks), `kodai-context` (deterministic `RepoMap`, `ContextBudget`, compaction, smart truncation), `kodai-verify` (K17 tiers 1–5, head+tail capture, env scrubbing, `--` separators + `rules/toolchains.toml`), `kodai-tools` (bounded & unified on `Workspace`), `kodai-core` (K3 dial v1, prompt families, sanitation, planner), `evals/kodaibench-mini/` T01–T10 + mock runner pass; real 7B baseline & 50k-file scale test in `docs/MANUAL_TESTS.md` |
| M05 | RAM Governor + Hibernate + memory CI | DONE (with gaps) | 2026-12-22 | `kodai-governor` (K1 state machine, hysteresis, `Wake`, auto-budget, bounded ring buffer, action executors), `kodai-engine::kv_cache` (K9 fail-closed LRU store + startup `enforce_budget()`, `/slots` save/restore client, `IdleUnloader`), `PromptBuilder` prefix discipline, `GovernorProbe`, `kodai eval mem` 20k-file gate (idle 6.65 MiB / peak 26.02 MiB / bin 11.82 MiB / 2.54s index), CI `memory` + `cargo tree` job; automatic per-turn KV save/restore + engine relaunch/idle-unload daemon + real 6k-token prefill benchmark remain pending |
| M06 | OS sandbox | TODO |  |  |
| M07 | UX / TUI / Blast-Radius / X-ray | TODO |  |  |
| M08 | Shadow Workspace + Run Contract | TODO |  |  |
| M09 | Routing / escalation / privacy | TODO |  |  |
| M10 | GPU Mesh + Model Exam | TODO |  |  |
| M11 | Ecosystem (MCP, LSP, plugins, lessons, docs) | TODO |  |  |
| M12 | Polish + 1.0 | TODO |  |  |
| M13 | Wave 2 Originals | TODO |  |  |

---

## 3. Kodai Originals Tracker (K1–K26)

| ID | Name | Target Milestone | Status |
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

---

## Update & Milestone History

| Timestamp | Commit | Milestone | Update Summary |
|---|---|---|---|
| 2027-01-02 14:02 UTC | `c329064` | M06 (ready to start; M05 DONE with gaps) | Routine updates |
| 2027-01-02 13:45 UTC | `6a080ba` | M06 (ready to start; M05 DONE with gaps) | Fix CI lint deprecation, Windows supervisor crash detection, and untrack __pycache__ |
| 2026-12-31 18:39 UTC | `fd352d5` | M06 (ready to start; M05 DONE with gaps) | NORMAL UPDATES |
| 2026-12-31 18:37 UTC | `fd352d5` | M06 (ready to start; M05 DONE with gaps) | Full-repo audit remediation, security/correctness fixes, CI/scripts hardening, and README/docs refresh (ADR-030) |
| 2026-12-30 17:52 UTC | `12cef7d` | M06 (ready to start; M05 DONE with gaps) | REGULAR UPDATES |
| 2026-12-30 17:51 UTC | `12cef7d` | M06 (ready to start; M05 DONE with gaps) | Pre-M06 hardening, M02/M04/M05 live wiring, and README/docs refresh |
| 2026-12-21 19:33 UTC | `f6c59a4` | M06 (ready to start; M05 DONE with gaps) | updates |
| 2026-12-21 19:31 UTC | `f6c59a4` | M06 (ready to start; M05 DONE with gaps) | Completed M04 and M05: small-model quality, RAM Governor, Hibernate KV snapshots, memory CI gate |
| 2026-12-21 19:23 UTC | `f6c59a4` | M05 (ready to start; M04 DONE with gaps) | Completed M04: index, repo map, edit compiler, planner, tiered verification, KodaiBench-mini v0 |
| 2026-12-13 05:22 UTC | `97ae9d0` | M04 (ready to start; M03 DONE with gaps) | Routine Updates |
| 2026-12-13 05:14 UTC | `d3c9254` | M04 (ready to start; M03 DONE with gaps) | Untrack local push_to_github.py helper from GitHub |
| 2026-12-13 05:14 UTC | `d3c9254` | M04 (ready to start; M03 DONE with gaps) | Untrack local push_to_github.py helper from GitHub |
| 2026-12-12 20:05 UTC | `3cae6f3` | M04 (ready to start; M03 DONE with gaps) | Fix Windows git core.autocrlf test in kodai-shadow |
| 2026-12-12 19:56 UTC | `f2c01fa` | M04 (ready to start; M03 DONE with gaps) | Fix Windows Job Object build, cargo-deny advisories/licenses, and git author tracking |
| 2026-12-12 19:37 UTC | `a090011` | M04 (ready to start; M03 DONE with gaps) | Routine App Updates |
| 2026-12-12 19:36 UTC | `a090011` | M04 (ready to start; M03 DONE with gaps) | Completed M03: local inference engine, hardware detection, and model manager |
| 2026-11-28 20:16 UTC | `8ee6dbd` | M03 (ready to start; M02 DONE with gaps) | NEW UPDATES |
| 2026-11-28 20:02 UTC | `b1faded` | M02 (ready to start; M01 DONE with gaps) | NEW UPDATES |
| 2026-11-28 20:01 UTC | `b1faded` | M02 (ready to start; M01 DONE with gaps) | Completed M01: provider layer, tools, checkpoints, agent loop, and CLI run/undo/session |
| 2026-11-28 19:48 UTC | `6e7cc70` | M01 (ready to start; M00 DONE with gaps) | FIRST OFFICIAL BUILD |
| 2026-11-28 19:48 UTC | `79c0a34` | M01 (ready to start; M00 DONE with gaps) | FIRST OFFICIAL BUILD |
| 2026-11-28 19:47 UTC | `991d517` | M01 (ready to start; M00 DONE with gaps) | FIRST OFFICIAL BUILD |
| 2026-11-28 19:44 UTC | `991d517` | M01 (ready to start; M00 DONE with gaps) | Completed M00: workspace, kodai-core, kodai-cli, CI, CHECKER.md, and push_to_github.py |
| 2026-11-28 19:38 UTC | `991d517` | M00 (not started) | Initialized CHECKER.md and push_to_github.py |

---

## How This System Stays Updated

1. **Automatic on Milestone Completion:** Run `python3 scripts/update_checker.py --run-cargo --note "Completed Mxx"`.
2. **Local Git Hook (optional):** `.git/hooks/post-commit` or manual invocation keeps `CHECKER.md` in sync.
