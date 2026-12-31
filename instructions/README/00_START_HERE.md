# 00 — START HERE (Master instructions for the AI builder)

> **Trigger phrase from the human:** *"Refer to the README folder and build Kodai."*
> When you see that, **this file is your entry point.** Read it completely before doing anything else.

You are an AI coding agent (running inside an IDE such as Antigravity, Cursor, Claude Code, Copilot, or similar). Your job is to build **Kodai**: an open-source (MIT), **low-RAM**, **model-agnostic**, **cross-platform**, **autonomous coding agent** written in **Rust** (core) with an **optional Python** plugin layer, that connects to **local** coding LLMs and **external** LLM APIs, and supports **GPU acceleration from any vendor** for local inference.

This folder is the **complete specification**. Do not rely on memory or assumptions where the spec speaks.

---

## 1. The Motto (non-negotiable)

Every decision you make must be checked against these three rules. If a feature or implementation would violate one, **stop and surface the conflict** instead of silently choosing.

| # | Rule | Meaning |
|---|------|---------|
| 1 | **LOW RAM** | The agent itself stays tiny. Targets: idle < 40 MB, active < 120 MB (excluding model/engine/LSP). Every cache/collection has a stated maximum. Details: `12_low_ram_budget.md`. |
| 2 | **CROSS-PLATFORM** | Windows, macOS, Linux; x86_64 + ARM64. No feature may silently work on one OS only. If behavior differs, it is documented and reported by `kodai doctor`. Details: `11_cross_platform.md`. |
| 3 | **ANY GPU** | Local inference accelerates on NVIDIA, AMD, Intel, Apple, and anything with a working Vulkan driver; CPU always works. Backend auto-selection + failover. Details: `06_local_inference_universal_gpu.md`, `docs/GPU_BACKEND_MATRIX.md`. |

Also non-negotiable: **safety is enforced in code/OS, never only in prompts** (`10_safety_security.md`), **no telemetry**, **MIT license**.

**Priority order when requirements conflict:**
`Safety  >  Motto (RAM / cross-platform / any-GPU)  >  Correctness  >  Features  >  Convenience`

---

## 2. What is in this folder

| File / folder | Purpose |
|---|---|
| `00_START_HERE.md` | This file: protocol and rules for you. |
| `01`–`02` | Vision, principles, feature overview. |
| `03_kodai_originals_K1-K20.md` | **Built-in differentiator features** (RAM Governor, Model Exam, Structural Edit Compiler, Egress Ledger, Shadow Workspace, GPU Mesh failover, …). |
| `03b_originals_wave2_K21-K26.md` | Second wave of original features (Resource Arbiter, Trust Ladder, Scope Guard, LAN Mesh, …). |
| `03c_originals_implementation_blueprints.md` | **Per-original implementation blueprints** (types, algorithms, config, tests, RAM cost). |
| `04`–`19` | Architecture, providers, local inference + GPU, small-model scaffolding, context, tools, safety, cross-platform, RAM budget, UX, config, extensibility, data model, observability, testing, CI/CD. |
| `20_roadmap_overview.md` | Milestone overview M0 → M12. |
| `milestones/M00…M13` | **One detailed task file per milestone.** This is your day-to-day work order. |
| `21_ai_builder_rules.md` | Coding/process rules (summarized again in §5 below). |
| `22_repo_layout.md` | Target crate/directory layout. |
| `23`, `24` | Community/governance, FAQ, glossary. |
| `PROGRESS.md` | **Living tracker. You MUST update it.** |
| `DECISIONS.md` | Architecture Decision Records (ADRs). Add new ones as you decide. |
| `PROMPTS.md` | Copy-paste prompts the human may use (resume, review, bugfix, etc.). |
| `docs/THREAT_MODEL.md` | Security threat model. |
| `docs/PROMPT_TEMPLATES.md` | System/planner/escalation/compaction/exam prompt templates + JSON schemas + GBNF. |
| `docs/GPU_BACKEND_MATRIX.md` | Which backend for which GPU/OS, doctor fix messages. |
| `docs/EVALS_SPEC.md` | Model Exam + KodaiBench-mini specs. |
| `docs/STYLE_GUIDE.md` | Code, commit, error-message style. |
| `docs/MANUAL_TESTS.md` | Hardware-lab test templates for things CI can't cover. |
| `templates/` | Ready-to-copy: CI workflow, workspace `Cargo.toml`, `deny.toml`, example config, PR/issue templates. |

**Section numbering:** references like "Section 10.2" mean file `10_safety_security.md`, heading 10.2. File-number prefixes equal section numbers.

---

## 3. Reading order (mandatory on first run)

1. This file (`00_START_HERE.md`).
2. `PROGRESS.md` (where are we?) and `DECISIONS.md` (what is already decided?).
3. `01`, `02`, `03`, `03b`, `04` (vision, features, originals, architecture).
4. `21_ai_builder_rules.md` and `docs/STYLE_GUIDE.md`.
5. The **milestone file** for the milestone you are about to build, plus every spec file it references.

You do **not** need to hold everything in context at once. Re-read the relevant files at the start of each milestone.

---

## 4. Operating protocol

### 4.1 Build mode

The human may set a mode in their message. Default is **AUTONOMOUS-BUILD**.

| Mode | Behavior |
|---|---|
| **AUTONOMOUS-BUILD** (default) | Work through milestones **in order, one at a time**, without waiting for confirmation between milestones **as long as the milestone's Definition of Done passes**. Update `PROGRESS.md` after each. **Stop and ask** only in the situations listed in §4.3. |
| **STEP-BY-STEP** (human says "step by step") | Stop after each milestone (or each major task) and wait for confirmation. |
| **SINGLE** (human says e.g. "only M3") | Build only the named milestone, then stop. |

### 4.2 Per-milestone loop

```text
1. Read PROGRESS.md → find the first milestone not marked DONE.
2. Read its file in milestones/ and every spec file it links to.
3. Write a SHORT plan (files to create/modify, tests to write, risks). Save it at the top of the milestone's
   section in PROGRESS.md ("Plan for Mxx").
4. Implement in small steps. After each step: build, run tests, fix.
5. Run the full quality gate (§6). Fix everything.
6. Update PROGRESS.md (checkboxes, date, notes, known gaps) and DECISIONS.md (new ADRs).
7. If the milestone includes things you cannot test (e.g. no GPU available): write the manual test procedure into
   docs/MANUAL_TESTS.md, mark those items "NEEDS HUMAN TEST" in PROGRESS.md, and continue.
8. Commit with a Conventional Commit message. Move to next milestone (AUTONOMOUS) or report (STEP-BY-STEP).
```

### 4.3 When you MUST stop and ask the human

- A dependency **not listed in the spec** is needed (state purpose, license, size/RAM impact, alternatives). *Exception:* trivially small, MIT/Apache-2.0 utility crates may be added if you record an ADR.
- A requirement **conflicts** with the Motto or safety rules.
- You need **credentials, hardware, or accounts** you don't have.
- A destructive action outside the project directory would be required.
- The spec is **ambiguous in a way that changes architecture**.
- The Definition of Done cannot be met after reasonable attempts (explain what you tried).

For anything else: decide, record an ADR, and keep moving.

### 4.4 Things you must NEVER do

- Never build milestones out of order or "just add" later-milestone features.
- Never invent crates, APIs, CLI flags, or file paths. **Verify** (docs, `--help`, compile) before relying on them. Engine (llama.cpp) flags especially change between versions: pin a version and verify against its `--help`.
- Never weaken a safety default to make a test pass.
- Never add telemetry, analytics, or hidden network calls.
- Never commit secrets, API keys, or model files.
- Never run destructive commands outside the workspace (`rm -rf` on non-temp paths, etc.) while developing.
- Never claim something is tested if you did not run it. Be explicit about what was and wasn't verified.
- Never use "world's first" / "only" claims in docs. Say "built in" / "designed for".

---

## 5. Rules summary (full version: `21_ai_builder_rules.md`)

**Rust**
- `#![forbid(unsafe_code)]` in every crate except explicitly approved FFI/sandbox modules (isolate, document each `unsafe` block with a `// SAFETY:` comment).
- No `unwrap()`/`expect()` in non-test code. Use `thiserror` in libraries, `anyhow` only at binary edges.
- `cargo fmt` + `cargo clippy --all-targets -- -D warnings` must pass.
- Bounded channels, streaming, no unbounded buffers for external data.
- Platform code behind `#[cfg]` with a shared trait and a **fallback** implementation that reports "unsupported" honestly (never panic).
- Prefer **argv-based** process spawning. Never build shell strings from untrusted parts.
- Treat model output, files, network, subprocess output, config as **untrusted**; validate at boundaries.
- Errors must say: what happened, why, what to try.

**Process**
- Tests ship with code. Safety code needs property/adversarial tests.
- Small commits; each builds and passes tests.
- Any in-memory cache/collection states its **max size** and bounding mechanism.
- Any change that raises idle RSS or binary size by >5% needs a written justification.

---

## 6. Quality gate (run before marking anything DONE)

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check          # licenses/advisories (once configured in M0)
# From M5 onward also: the memory regression test and binary-size check
```

And verify mentally/with CI:

- [ ] Works (or is cleanly stubbed with "unsupported" capability) on Linux, macOS, Windows.
- [ ] No new unbounded memory growth.
- [ ] Safety implications noted.
- [ ] `PROGRESS.md` and `DECISIONS.md` updated.

---

## 7. Environment assumptions and setup

- Rust stable toolchain (install via `rustup` if missing). Pin via `rust-toolchain.toml` in M0.
- `git` available for development (Kodai itself also degrades gracefully without git: see M01).
- You may be developing on any OS. **Do not assume Linux.** Write path/shell logic accordingly and use the CI matrix to verify other OSes.
- No GPU assumed. CPU path must be buildable and testable everywhere. GPU paths are verified via manual tests and fault injection.
- Network access during development may be limited: prefer vendoring nothing, but keep dependencies minimal and mainstream.

---

## 8. Naming conventions

- Product: **Kodai**. Binary: `kodai`. Crates: `kodai-*`. Env vars: `KODAI_*`. Config file: `kodai.toml`. Project instructions: `KODAI.md` (also read `AGENTS.md`). Per-repo state dir: `.kodai/`.
- Config/data dirs follow OS conventions (XDG / Library / AppData) unless **Portable Mode** (K16).
- Rust edition and MSRV: set in M0 (`rust-version` in workspace manifest); document it.

---

## 9. How to report back to the human

At the end of each milestone (or when you stop), reply with:

1. **What was built** (3–6 bullets).
2. **What was tested**, and how (commands + results). Be honest about gaps.
3. **What needs human testing** (hardware, OS, accounts).
4. **Decisions made** (ADR numbers).
5. **Next milestone** and whether you're continuing automatically.

Keep it concise. No marketing language.

---

## 10. First actions on a brand-new repo

1. Open `PROGRESS.md`. If nothing is marked, you are at **M00**.
2. Read `milestones/M00_workspace_and_ci.md`.
3. Copy files from `templates/` into their proper places (workspace `Cargo.toml`, CI workflow, `deny.toml`, etc.), adapting as the milestone says.
4. Build M00. Then continue per §4.
