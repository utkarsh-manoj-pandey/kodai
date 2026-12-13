# CHECKER.md — Kodai Spec Compliance & Progress Report

> **Auto-maintained by [`scripts/update_checker.py`](scripts/update_checker.py)** against [`instructions/README/`](instructions/README/00_START_HERE.md).
> This file is updated after every milestone completion and before/during every repository update.

## Executive Summary

- **Last Checked:** 2026-12-13 05:22 UTC
- **Git Branch / Commit:** `main` @ `97ae9d0` (uncommitted changes: 0)
- **Current Milestone:** M04 (ready to start; M03 DONE with gaps)
- **Milestones Completed:** 4 / 14
- **Kodai Originals Completed:** 0 / 25

---

## 1. Non-Negotiable Rules & Spec Compliance

| Rule / Spec Requirement | Source | Status | Verification Detail |
|---|---|---|---|
| Root repo files & CI workflow | `22_repo_layout.md` | **PASS** | All 13/13 root repo files present |
| All 19 workspace crates present | `22_repo_layout.md` | **PASS** | All 19/19 crates present |
| `#![forbid(unsafe_code)]` policy | `21_ai_builder_rules.md` | **PASS** | Verified across 19 crate(s) |
| No `.unwrap()` in non-test code | `21_ai_builder_rules.md` | **PASS** | 0 .unwrap() calls in non-test code |
| No `dirs::`/`directories::` outside `Paths` | `M00_workspace_and_ci.md` | **PASS** | No direct directories::/dirs:: usage outside kodai-core/src/paths.rs |
| MIT License & No Telemetry | `00_START_HERE.md §1` | **PASS** | MIT LICENSE present; no telemetry code |

---

## 2. Milestone Progress Report (`instructions/README/PROGRESS.md`)

| ID | Title | Status | Date | Notes / Gaps |
|---|---|---|---|---|
| M00 | Workspace, config, logging, CI | DONE (with gaps) | 2026-11-29 | Linux build/fmt/clippy/tests pass; multi-OS CI & `cargo deny` pending GitHub push |
| M01 | Provider layer + minimal agent loop | DONE (with gaps) | 2026-11-29 | Mock/local HTTP tests pass; live Ollama/Cloud API test in `docs/MANUAL_TESTS.md` |
| M02 | Safety core v1 | DONE (with gaps) | 2026-11-29 | Linux suite (paths/permissions/cmdparse 300+/10k fuzz-smoke/audit/process-tree) passes; Windows Job Objects/junctions & 60s `cargo-fuzz` in `docs/MANUAL_TESTS.md` |
| M03 | Local inference (managed engine) | DONE (with gaps) | 2026-12-13 | Fake-engine supervisor/provider, manifest/zip-slip/resume, `llama-server --help` flag check, GGUF parser, SQLite registry, memory math, grammar tool calling, and `doctor --gpu` pass; real GGUF pull/run, Vulkan/Metal GPU, Windows/macOS orphan tests, and `engines.json` release checksum pinning in `docs/MANUAL_TESTS.md` |
| M04 | Small-model quality | TODO |  |  |
| M05 | RAM Governor + Hibernate + memory CI | TODO |  |  |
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

---

## Update & Milestone History

| Timestamp | Commit | Milestone | Update Summary |
|---|---|---|---|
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
