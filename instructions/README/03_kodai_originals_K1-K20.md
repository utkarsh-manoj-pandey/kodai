# 3. Kodai Originals: what makes Kodai different

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

This section lists capabilities Kodai aims to deliver as **first-class, built-in features**. Several ideas exist in partial form elsewhere (for example, repo maps and checkpoints appear in other tools). Kodai's goal is to combine them under the Low-RAM / Cross-platform / Any-GPU motto and to go further on the specific items below.

> **Marketing honesty rule:** do **not** claim "world's first" for any item without checking current projects at release time. Say "built in" or "designed for" instead.

Each Original has: **Problem**, **Design**, **Implementation notes**, **Acceptance criteria**. Originals are tagged with the milestone that should deliver them in Section 20.

---

### K1. RAM Governor: an enforced, adaptive memory budget

**Problem.** "Low RAM" is usually a marketing claim with no enforcement. Agents and model servers balloon with context, caches, and indexes.

**Design.** Kodai owns a **RAM budget** (default: auto-computed as a fraction of free RAM; user-overridable). A small background governor samples process RSS (agent plus engine sidecar) and system free memory, then *takes action* before the OS starts swapping:

| Pressure level | Action |
|---|---|
| Green | Normal operation. |
| Yellow | Shrink retrieval windows, drop cached tool outputs, run compaction early, lower batch size. |
| Orange | Quantize KV cache further (e.g., f16 to q8 to q4), reduce context size on next load, pause indexing. |
| Red | Unload the model (Hibernate, see K9), finish current step on a cloud fallback if allowed, or checkpoint and pause with a clear message. |

The TUI shows a **live RAM meter** (agent / engine / budget). `kodai doctor` reports the budget and what the governor would do.

**Implementation notes.**
- Use `sysinfo` (or platform APIs) for RSS and available memory; sample every 500 ms to 2 s, adaptive.
- Governor is a trait-driven state machine with injectable thresholds (testable without real memory pressure).
- Engine sidecar RSS is measured by PID; engine restarts with new parameters when needed.
- Every action is logged to the audit log with the reason.

**Acceptance criteria.**
- With a synthetic memory limit (container cgroup or test harness), Kodai never exceeds the configured budget by more than 10% for more than 5 seconds.
- Governor transitions are unit-tested with a fake memory source.
- Idle agent RSS (no model loaded) is **under 40 MB (target)**.

---

### K2. Model Exam: automatic capability calibration

**Problem.** Model "specs" (parameter count, advertised context) say little about how a model behaves in an agent loop. Hand-written profiles go stale.

**Design.** `kodai models exam <model>` runs a **short, deterministic mini-benchmark (about 2 to 5 minutes on a small model)** and stores a measured **capability profile**:

- **Tool-call validity rate** (free-form vs. grammar-constrained).
- **Edit accuracy** per edit format (search/replace, diff, structural DSL, whole-file).
- **Instruction adherence** (obeys "only output X").
- **Effective context** (needle-in-haystack at 25/50/75/100% of advertised context).
- **Speed** (prompt-processing tok/s, generation tok/s on *this* machine and backend).
- **Self-repair rate** (fixes a seeded compile error within N attempts).

The result feeds the **Scaffold Dial (K3)** and the router (Section 5.4). Exams are cached per (model hash, quantization, backend, machine class). Users can share anonymized exam results *manually* as JSON (no telemetry).

**Implementation notes.**
- Exam tasks live in `/evals/exam/` as small fixtures (tiny repos with known answers), executed through the same agent loop used in production, not a separate code path.
- Python harness (optional) can run extended exams; the core ships a Rust-native minimal exam.
- Profiles are versioned and stored in TOML next to model metadata.

**Acceptance criteria.**
- Exam is reproducible: same model, same seed, same machine yields results within a documented tolerance.
- Exam output is a valid `CapabilityProfile` consumed by the router with no manual editing.

---

### K3. Scaffold Dial: adaptive hand-holding

**Problem.** One-size-fits-all prompting wastes strong models and breaks weak ones.

**Design.** A single dial (0 to 10) controls how much structure the harness imposes, derived from the Model Exam (K2):

| Dial | Behavior |
|---|---|
| 0 to 2 (very weak model) | Grammar-forced tool calls only; one-file-at-a-time; tiny steps; structural edits only; mandatory verify after every edit; very short context. |
| 3 to 5 | Grammar-constrained or JSON-schema tools; search/replace edits; planner produces short checklists; verify per edit batch. |
| 6 to 8 | Native tool calling; unified diffs allowed; larger steps; verify per step. |
| 9 to 10 (strong cloud model) | Minimal scaffolding; long-horizon autonomy; parallel tool calls; verify at milestones. |

The dial can **move at runtime**: repeated failures raise scaffolding; repeated clean successes lower it (saving tokens and time).

**Acceptance criteria.**
- The same task run at dial 2 vs. dial 8 produces different prompt/edit/verify behavior (golden tests).
- Dial changes are logged and visible in the TUI.

---

### K4. Structural Edit Compiler: models describe intent, Kodai writes the patch

**Problem.** Small models are bad at reproducing exact text for search/replace and bad at line numbers for diffs. Failed patch application is the #1 cause of agent loops.

**Design.** Instead of asking the model for raw patches, Kodai offers a compact **Edit Intent DSL** (JSON, grammar-constrained) that is **compiled by Kodai** into exact, validated patches using tree-sitter and LSP:

```json
{"op": "replace_symbol_body", "file": "src/config.rs", "symbol": "parse_config", "new_body": "..."}
{"op": "insert_after_symbol", "file": "src/config.rs", "symbol": "Config", "code": "..."}
{"op": "add_import", "file": "src/main.rs", "import": "use std::path::PathBuf;"}
{"op": "rename_symbol", "file": "src/lib.rs", "symbol": "old_name", "to": "new_name"}
{"op": "delete_symbol", "file": "src/util.rs", "symbol": "unused_helper"}
{"op": "replace_lines", "file": "README.md", "from": 12, "to": 14, "text": "..."}
{"op": "search_replace", "file": "x.py", "search": "...", "replace": "..."}
```

Key properties:
- The model **never reproduces unchanged code**, which saves tokens and removes a whole class of errors.
- **Fuzzy anchoring:** if `symbol` is slightly wrong (typo, wrong case), Kodai suggests the nearest match and either auto-corrects (low-risk) or asks.
- **Pre-flight parse check:** after applying in memory, re-parse with tree-sitter; if the result has new syntax errors, reject before writing to disk and return a precise error to the model.
- **Language coverage degrades gracefully:** languages without a grammar fall back to `search_replace` / `replace_lines`.

**Acceptance criteria.**
- A property-test suite applies random valid intents to fixture files and verifies the output parses.
- At least Rust, Python, JavaScript/TypeScript, Go, Java, C/C++ have symbol-level ops in v1.
- Invalid intents never corrupt files (fuzzed).

---

### K5. Egress Ledger, Context Diet, and Reversible Secret Tokenization

**Problem.** Users of cloud models cannot easily answer: *what exactly did my code send, and could secrets have leaked?*

**Design.** Three cooperating features:

1. **Egress Ledger.** Every byte sent to any external endpoint is recorded: destination, timestamp, token count, a **content hash**, and a diff-style preview of what was included. `kodai ledger` shows it; the TUI has a live "sent to cloud" panel. A **Pre-send Preview** mode shows the exact payload before sending and requires approval (configurable per provider).
2. **Context Diet.** For cloud calls, Kodai builds the *smallest sufficient* context: signatures instead of bodies where possible, only relevant hunks, deduplicated tool output. A "token X-ray" view shows where the budget went.
3. **Reversible Secret Tokenization.** Detected secrets (API keys, tokens, passwords, private keys, high-entropy strings, `.env` values) are replaced with stable placeholders such as `<<SECRET_7f3a>>` *before* leaving the machine. The mapping stays local. If the model's output contains a placeholder (for example, in a code edit), Kodai substitutes the real value back locally. The cloud model never sees the secret; the edit still works.

**Implementation notes.**
- Secret detection: regex ruleset plus entropy heuristics plus file-path rules (`.env`, `*.pem`, `id_rsa`). Ruleset is data-driven and updatable.
- Placeholders are deterministic per session so repeated references stay consistent.
- Policy options: `never_send_paths = [...]`, `redact_mode = "tokenize" | "block" | "off"`.

**Acceptance criteria.**
- Red-team corpus of known secret formats: at least 95% detection (target), zero detected secrets in outbound payloads in tests.
- Round-trip test: a model edit containing a placeholder is correctly restored on disk.
- Ledger entries exist for 100% of outbound requests (tested by a mock server asserting no unlogged traffic).

---

### K6. Escalation Briefs: cascade routing with minimal handoff

**Problem.** Naive "fallback to GPT-class when stuck" resends the entire conversation, which is expensive, slow, and leaks context.

**Design.** When the local model is stuck (N failed verifications, loop detected, or low-confidence signals), Kodai **does not** forward the transcript. It composes an **Escalation Brief**:

- The goal of the *current sub-step only*.
- The minimal relevant code (symbol bodies plus signatures of dependencies).
- The failing test/compiler output (trimmed).
- A list of what was already tried (one line each).
- The required output format (usually Edit Intents, K4).

The stronger model (local-bigger or cloud) solves the **step**, Kodai applies and verifies it, and control returns to the cheap model. Per-task and per-day **cost caps** apply, and the user sees "Escalated step 4 of 9 to <model>: 1,240 tokens, about $0.004."

**Acceptance criteria.**
- Escalation payloads are at least 5x smaller than full-transcript forwarding on benchmark tasks (target).
- Escalation honors privacy policy (local-only mode disables cloud escalation but may escalate to a larger local model).

---

### K7. Shadow Workspace: copy-on-write sandboxed trial runs

**Problem.** Agents that edit your working tree directly are risky, and a half-finished attempt pollutes your repo.

**Design.** In Auto mode, Kodai works in a **Shadow Workspace**, a cheap, isolated copy of the repo, and only merges into the real tree when verification passes and the user (or policy) approves.

Implementation strategy by platform (pick best available, report which one is used):

1. `git worktree` (universal baseline; very cheap on disk).
2. Reflink / copy-on-write clone where supported (APFS `clonefile`, Btrfs/XFS `reflink`, ReFS block cloning).
3. Hardlink-farm plus copy-on-write-on-first-write fallback.
4. Full copy as the last resort (with size warning).

The review step shows a **hunk-level accept/reject UI**; accepted hunks are applied to the real tree via a checkpointed commit. Build artifacts (`target/`, `node_modules/`) are excluded or linked read-only to save disk and RAM.

**Acceptance criteria.**
- A failed or abandoned run leaves the real working tree byte-identical (tested).
- Shadow creation of a 10k-file repo completes in **under 3 s on SSD (target)** using the best available strategy.

---

### K8. Flight Recorder and deterministic replay

**Problem.** Agent bugs are hard to reproduce; model nondeterminism makes debugging painful; evals are hard to compare.

**Design.** Every session writes a compact **flight record**: prompts (post-redaction), model parameters and seeds, tool calls and results, file hashes, governor events, and timing. `kodai session replay <id>` can:

- **Replay offline** using recorded model outputs (no model needed) to reproduce harness behavior exactly.
- **Re-run with a different model** against the same recorded task and environment snapshot, producing a comparison report.
- Export a **sanitized bug-report bundle** (`kodai session export --redact`) users can attach to GitHub issues.

**Acceptance criteria.**
- Offline replay yields identical tool-call sequence and file results (golden test).
- Flight records are **compressed (zstd)** and append-only; typical session under a few MB (target).

---

### K9. Hibernate: persistent KV-cache snapshots and idle unload

**Problem.** On slow CPUs and small GPUs, re-processing a long prompt after every restart is painfully slow, and a resident model wastes RAM while the user is thinking.

**Design.**
- **KV snapshots:** save the engine's KV/prompt cache for the stable prefix (system prompt, repo map, `KODAI.md`) to disk (compressed, mmap-friendly). Resuming a session loads the snapshot instead of re-prefilling thousands of tokens.
- **Idle unload:** after N minutes idle (configurable) or on RAM pressure (K1), the engine sidecar is stopped, which frees all model RAM and VRAM. On next use it reloads via mmap and restores the snapshot.
- **Prefix-stability discipline:** the prompt builder keeps the stable prefix byte-identical across turns to maximize cache hits.

**Notes.** Engine process isolation (sidecar) makes full unload trivial and robust. Snapshot compatibility is keyed to (model hash, quantization, context size, engine version) and invalidated on mismatch.

**Acceptance criteria.**
- Resume of a 6k-token prefix is at least 5x faster with snapshot than without on CPU (target; document measurements).
- After idle-unload, engine RSS is near zero and reload works without user action.

---

### K10. Universal GPU Mesh: any-vendor acceleration with auto-selection and hot failover

**Problem.** "Supports GPUs" usually means "supports NVIDIA, and AMD if you're lucky." Users with Intel, older, or integrated GPUs get nothing. Driver and backend crashes are fatal.

**Design.**
- **Multi-backend engine management:** Kodai manages multiple engine backends (CUDA, ROCm/HIP, Vulkan, Metal, SYCL, CPU variants, plus others the engine supports) and picks per machine.
- **Microbenchmark selection:** on first run (`kodai tune`), Kodai runs a short benchmark across viable backends and devices and **chooses the fastest *working* one**, because on some machines Vulkan beats the "native" backend and vice versa. Results are cached and re-validated when drivers change.
- **Hybrid split:** partial GPU offload auto-tuned to free VRAM; optionally spreads layers across CPU plus iGPU plus dGPU when the engine supports it.
- **Hot failover:** if a backend crashes, OOMs, or hangs, the supervisor restarts the engine on the **next backend in the preference list** (ending at CPU) and continues the session, with a visible notice. No lost work.
- **GPU Doctor:** `kodai doctor --gpu` diagnoses missing drivers/runtimes (for example, no Vulkan ICD, wrong HIP version) and prints **vendor-specific, OS-specific fix steps**.
- **Honest labeling:** the UI always shows which backend and device are active and the offload percentage.

**Acceptance criteria.**
- Matrix tests (CI where hardware allows, manual lab otherwise) for: NVIDIA, AMD, Intel iGPU/Arc, Apple Silicon, CPU-only. Failover is tested by **fault injection** (kill the engine mid-generation; session must recover).
- `kodai tune` completes in **under 3 minutes (target)** and writes a reusable profile.

---

### K11. Blast-Radius Preview for shell commands

**Problem.** "Approve this command?" prompts are rubber-stamped because users can't judge impact quickly.

**Design.** Before asking approval for a non-trivial command, Kodai computes a **Blast-Radius Report**:

- Structural parse of the command (pipes, redirects, subshells, env, globs expanded).
- **Which paths could be read/written/deleted** (best-effort static analysis plus known-command knowledge base for `rm`, `mv`, `cp`, `git`, `npm`, `pip`, `cargo`, etc.).
- Whether it touches network, credentials, or paths outside the workspace.
- Optional **dry-run in the sandbox with a write-capturing overlay** (see K7), listing exactly which files *would* change, without changing them.
- A risk label (Low / Medium / High / Blocked) with reasons.

Approval UI example:

```text
Command: npm install left-pad-pro
Risk: MEDIUM  (network + new dependency)
Would write: ./node_modules/** (≈ 214 files), ./package.json, ./package-lock.json
Would NOT touch: anything outside workspace
Package check: "left-pad-pro" is 3 days old, 12 downloads  → ⚠ possible typosquat
[a]llow once  [A]llow for session  [d]eny  [e]xplain
```

**Acceptance criteria.**
- Parser handles chaining, subshells, command substitution, here-docs, and PowerShell/cmd variants (fuzzed).
- Report generation takes **under 200 ms (target)** for the static path.

---

### K12. Lesson Ledger: tiny, local, per-repo learning

**Problem.** Agents repeat the same mistakes in the same repo ("this project uses `pnpm`, not `npm`"; "tests need `FOO=1`"; "don't edit generated files").

**Design.** A small, human-readable, user-editable `lessons` store per repo (`.kodai/lessons.md` plus an index in SQLite). Lessons are created when:
- A verification failure is followed by a successful fix (extract: cause, fix, scope).
- The user corrects the agent ("no, use pnpm") with `/learn` or detected correction phrases.
- A command fails in a repeatable way.

Lessons are **retrieved by relevance** (keyword plus symbol/file scope) and injected as one-liners, with a hard token cap. Users can review, edit, pin, or delete lessons. Lessons are **never** sent to the cloud unless the user opts in, and they pass through the secret redactor.

**Acceptance criteria.**
- Lessons injection never exceeds its token cap.
- A repeated mistake scenario in the eval suite improves on the second run.

---

### K13. Run Contract: budgeted autonomy

**Problem.** "Run autonomously" is vague. Users want bounded, predictable runs.

**Design.** Before an autonomous run, Kodai produces a short **Run Contract** that the user can edit/approve:

```text
Goal:        Add pagination to /users endpoint
Success:     `cargo test users::` passes; no clippy warnings
Budgets:     time 20 min · tokens 150k · cloud spend $0.25 · RAM 3.5 GB · max 15 files changed
Allowed:     edit src/**, tests/**; run cargo; no network; no new dependencies
Escalation:  allowed to <model> up to $0.10
Stop when:   success criteria met OR any budget exhausted
```

The agent plans *within* the contract, reports remaining budget as it goes, and ends with a **receipt**: what changed, verification evidence, budget used, and what it could not do. Contracts can be saved as templates.

**Acceptance criteria.**
- Every budget is enforced by the runtime, not by prompting the model.
- The run always ends with a receipt, even when aborted or budget-exhausted.

---

### K14. Offline Docs Pack

**Problem.** Local-only users lack access to up-to-date library docs, so small models hallucinate APIs.

**Design.** `kodai docs install <lang|lib>` downloads compact, license-compatible documentation packs (for example, language references and popular library docs from sources that permit redistribution) into a **compressed, searchable local index** (SQLite FTS5). The agent queries it via a `docs_search` tool and cites the doc entry. Packs are versioned, checksummed, optional, and small by default. Also supports indexing a project's *own* dependency docs (`node_modules/**/README`, Rust `cargo doc`, Python docstrings).

**Acceptance criteria.**
- Works fully offline after install.
- Index memory use stays within the budget (mmap, lazy load).
- Check licenses of each pack source before redistribution; the pack manifest records the license.

---

### K15. Power, thermal, and battery awareness

**Problem.** Local inference can drain a laptop and cause thermal throttling that silently tanks speed.

**Design.** Kodai reads battery state and (where available) thermal/power hints:
- On battery: reduce threads/GPU offload, shorten contexts, prefer cloud escalation if allowed, and warn before long runs.
- On thermal throttling (detected by sustained tok/s drop): auto-reduce threads/batch to stabilize speed.
- Optional **energy estimate** in the run receipt (rough Wh), clearly labeled as an estimate.

**Acceptance criteria.**
- Policy engine is unit-tested with fake battery/thermal sources.
- Feature is a no-op (not an error) on platforms/hardware without the signals.

---

### K16. Portable Mode: zero-install, relocatable, USB-friendly

**Problem.** Locked-down machines and quick trials need to run without installation or admin rights.

**Design.** `kodai --portable` (or a `portable.flag` file beside the binary) keeps **all** state (config, models, engines, caches, sessions, lessons) in a folder next to the executable. No registry writes, no home-directory pollution. The folder can be copied between machines of the same OS; engine backends are re-detected on startup.

**Acceptance criteria.**
- With portable mode on, a filesystem-watch test confirms no writes outside the portable directory (except OS temp and user-chosen workspace).

---

### K17. Tiered verification (Oracle Mode)

**Problem.** Running the full test suite after every tiny edit is too slow on weak machines, but never verifying is dangerous.

**Design.** The verifier picks the **cheapest check that can still catch the likely error**, escalating only as needed:

1. Syntax parse (tree-sitter), milliseconds.
2. Type check / compile of affected unit only (`cargo check -p`, `tsc --noEmit`, `mypy` on changed files).
3. Linter on changed files.
4. Targeted tests (tests mapped to changed files/symbols via import graph or naming heuristics).
5. Full test suite, only at milestones or before declaring success.

Auto-detects the project's toolchain; users can override in `KODAI.md` or `kodai.toml`.

**Acceptance criteria.**
- Median verification time per edit on the benchmark suite is substantially lower than "always run everything" with equal final pass rates (target: report both).

---

### K18. Token X-ray and Budget Lens

**Design.** A TUI panel and `kodai explain-context` command showing exactly what occupies the context window right now: system prompt, instructions, repo map, retrieved snippets, history, tool outputs, lessons, each with token counts, plus what the compactor would drop next. Users can **pin** or **evict** items.

---

### K19. Self-diagnosing `kodai doctor`

**Design.** One command that checks: OS/arch, shell, git, RAM/VRAM, GPU devices and drivers, available backends, engine health, model integrity (hash), network reachability to configured providers, sandbox capability level on this OS, keychain access, permissions, and config validity. Output is a **human-readable report plus JSON**, with copy-paste fixes. This is the first thing asked for in any bug report.

---

### K20. Reserved slots for community Originals

Open an issue with the `original-proposal` label. Proposals must state how they serve **low RAM**, **cross-platform**, or **any-GPU** (or safety), include an acceptance test idea, and a RAM-cost estimate.
