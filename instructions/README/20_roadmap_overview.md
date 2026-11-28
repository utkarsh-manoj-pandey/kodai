# 20. Roadmap and milestones (build plan)

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

> **Instruction to AI builders:** implement milestones **in order**, one at a time. Each milestone has a *Definition of Done*. Do not start the next until the previous passes its checks. Whether you pause for human confirmation depends on the build mode in `00_START_HERE.md` §4.1 (default: continue automatically).
>
> **This file is the overview only.** The detailed work orders (deliverables, task order, interfaces, tests, pitfalls) are in `milestones/M00…M13`. Wave 2 Originals (K21–K26) are scheduled in `milestones/M13_wave2_originals.md`.

### M0: Workspace skeleton and CI
- [ ] Cargo workspace with crates per Section 22 (empty but compiling).
- [ ] `kodai --version`, `kodai doctor` (prints OS/arch/RAM/shell only).
- [ ] `tracing` logging, config loader (TOML, precedence rules), directories handling.
- [ ] CI: fmt, clippy `-D warnings`, tests on Linux/macOS/Windows; `cargo-deny` config.
- [ ] `LICENSE` (MIT), `README.md`, `CONTRIBUTING.md`, `SECURITY.md`, `CODE_OF_CONDUCT.md`.
- **DoD:** green CI on all three OSes; binary runs on all three.

### M1: Provider layer + minimal agent loop (cloud/local-server only)
- [ ] `LlmProvider` trait; **OpenAI-compatible** provider with streaming, retries, cancellation.
- [ ] Mock provider for tests (scripted responses).
- [ ] Minimal tools: `list_dir`, `read_file`, `search`, `write_file`/`edit` (search/replace).
- [ ] Basic agent loop; headless `kodai run "<task>"`.
- [ ] Ask-mode approval prompts (plain terminal).
- [ ] Git checkpoint before writes; `kodai undo`.
- **DoD:** can complete a simple multi-file task against Ollama/LM Studio *and* a cloud API; undo works; integration tests pass with the mock provider.

### M2: Safety core v1
- [ ] Path canonicalization/confinement (symlink/junction/`..`/Unicode/case safe).
- [ ] Protected paths; read-before-write; external-change detection; atomic writes.
- [ ] Permission engine with rules DSL, deny-wins, scopes.
- [ ] Structural command parser (bash + PowerShell + cmd) with ask-on-unparseable.
- [ ] Limits: steps/tokens/time/files; loop detection; Ctrl+C kills child tree.
- [ ] Hash-chained audit log + `kodai audit verify`.
- **DoD:** property tests + fuzz targets for path and command parsing; adversarial suite passes on all OSes.

### M3: Local inference (managed engine)
- [ ] Engine Supervisor: install (`kodai engine install` with checksum), start/stop, health, logs.
- [ ] Local engine provider via the sidecar's HTTP API; streaming; grammar/JSON-schema constraints.
- [ ] Hardware detection via engine device listing; `kodai doctor --gpu`.
- [ ] Model manager: `pull`, `list`, hash verify, disk preflight.
- [ ] CPU backend + **Vulkan** backend working on Win/Linux/macOS; Metal on macOS.
- **DoD:** a 3B to 7B GGUF runs fully offline through Kodai on all three OSes (CPU), plus GPU on at least one NVIDIA, one AMD, one Intel, one Apple machine (manual lab sign-off acceptable).

### M4: Small-model quality
- [ ] Tree-sitter integration (feature-gated languages); symbol index in SQLite; repo map.
- [ ] **Structural Edit Compiler (K4)** with pre-flight parse check.
- [ ] Planner (checklist) and per-step context building; context budgeter + compaction.
- [ ] **Tiered verification (K17)** with toolchain auto-detection.
- [ ] Prompt families + capability profiles; **Scaffold Dial (K3)** v1.
- **DoD:** KodaiBench-mini pass rate with a 7B local model meets a documented baseline; publish numbers.

### M5: RAM Governor and Hibernate
- [ ] `MemorySource` trait + governor state machine (K1) with all four levels.
- [ ] Engine relaunch with new context/KV params; idle unload; **KV snapshots (K9)**.
- [ ] Memory regression test in CI; binary-size check.
- **DoD:** idle < 40 MB and active < 120 MB (or documented, justified deviation); governor tests pass under simulated pressure.

### M6: Sandbox per OS
- [ ] `Sandbox` trait + Linux (Landlock+seccomp, bubblewrap fallback), macOS (Seatbelt), Windows (restricted token/Job Objects).
- [ ] Honest `capability_report()` surfaced in `doctor`.
- [ ] Network default-deny + allow-list for commands; scrubbed env; resource limits.
- [ ] Optional container mode.
- **DoD:** sandbox-escape suite passes per OS; gaps documented in `docs/sandbox-matrix.md`.

### M7: UX
- [ ] ratatui TUI (conversation, steps, diff preview, RAM meter, context X-ray).
- [ ] Plan / Ask / Auto modes; slash commands; session save/resume.
- [ ] **Blast-Radius Preview (K11)**.
- [ ] `kodai explain-context` (K18).
- **DoD:** usable end-to-end in the TUI on all three OSes, including a plain/headless fallback.

### M8: Shadow Workspace and Run Contract
- [ ] Shadow strategies (worktree, reflink, hardlink, copy) with auto-selection (K7).
- [ ] Hunk-level accept/reject; merge with checkpoint.
- [ ] **Run Contract (K13)**, budget enforcement, receipts.
- **DoD:** abandoned run leaves the real tree byte-identical (test); contract budgets enforced by runtime.

### M9: Routing, escalation, privacy
- [ ] Router with policies; capability-based selection.
- [ ] **Escalation Briefs (K6)**; cost caps; local-only mode with tests.
- [ ] **Egress Ledger, Pre-send Preview, Secret Tokenization (K5)**.
- [ ] Anthropic and Gemini native providers.
- **DoD:** red-team secret corpus passes; mock-server test proves zero unlogged egress; local-only mode proven.

### M10: GPU Mesh and Model Exam
- [ ] `kodai tune` microbenchmarks; backend preference list; layer-offload probing (K10).
- [ ] Hot failover with fault-injection tests.
- [ ] CUDA, ROCm/HIP, SYCL backends integrated via engine management.
- [ ] **Model Exam (K2)** feeding Scaffold Dial and router.
- **DoD:** failover test passes; exam reproducible; GPU matrix documented.

### M11: Ecosystem
- [ ] MCP client with trust prompts; LSP client (lazy, RAM-aware).
- [ ] Python plugin SDK (`kodai-py`) + sample plugins; WASM plugin runtime (feature-gated).
- [ ] Hooks, skills, capped subagents.
- [ ] **Lesson Ledger (K12)**, **Offline Docs Pack (K14)**.
- **DoD:** sample plugin runs sandboxed on all OSes; docs pack works offline.

### M12: Polish and 1.0
- [ ] **Flight Recorder + replay (K8)**; **Portable Mode (K16)**; **power/thermal (K15)**.
- [ ] Packaging (Homebrew, Scoop, winget, AUR, deb/rpm, installers); signed releases; SBOM.
- [ ] Docs site, tutorials, `docs/` complete; published benchmarks.
- [ ] Editor bridge (VS Code at minimum).
- **DoD:** 1.0 checklist complete; security review done; reproducible build attempt documented.
