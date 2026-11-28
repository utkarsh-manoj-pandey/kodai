# 03c. Originals: Implementation Blueprints (K1–K26)

> Concrete build guidance for every "Original" feature. The *why* lives in `03_kodai_originals_K1-K20.md` and `03b_originals_wave2_K21-K26.md`. This file is the *how*: crate, core types, algorithm, config keys, CLI/TUI surface, tests, RAM cost, failure modes.
> Types are **sketches**. Adapt names to what compiles, but keep the seams (traits/events) so features can be added without rewrites.

**Legend:** `Crate` = where the code lives (see `22_repo_layout.md`) · `Milestone` = when to build · `RAM` = expected steady-state cost (target).

---

## K1. RAM Governor
- **Crate:** `kodai-governor` · **Milestone:** M5 (trait seams in M0/M1) · **RAM:** < 1 MB
- **Core types:**
  ```rust
  pub enum Pressure { Green, Yellow, Orange, Red }
  pub struct MemSnapshot { pub rss_agent: u64, pub rss_engine: u64, pub sys_total: u64, pub sys_available: u64 }
  pub trait MemorySource { fn snapshot(&self) -> MemSnapshot; }          // real impl via sysinfo; fake for tests
  pub enum GovAction { ShrinkRetrieval, DropToolCache, CompactEarly, LowerBatch, QuantizeKv(KvType),
                       ReduceCtxNextLoad(u32), PauseIndexing, Hibernate, CloudFallback, CheckpointAndPause }
  pub struct Governor<S: MemorySource> { src: S, budget: Budget, state: Pressure, hysteresis: Hysteresis }
  impl<S: MemorySource> Governor<S> { pub fn tick(&mut self) -> Vec<GovAction>; }
  ```
- **Algorithm:** `used = rss_agent + rss_engine`; `ratio = used / budget`, also consider `sys_available`. Thresholds (default): Green < 0.70, Yellow < 0.85, Orange < 0.95, Red ≥ 0.95 **or** `sys_available < 5%` total. Use **hysteresis** (need 10% below threshold for 3 consecutive samples to step down) to prevent flapping. Sampling interval adaptive: 2 s Green, 500 ms Orange/Red.
- **Budget:** `"auto"` = `min(0.6 × total RAM, available − 1 GB)` floored to a sane minimum; user override in config (`budget.ram_mb`).
- **Surface:** TUI RAM meter (agent/engine/budget); `kodai doctor` prints computed budget + planned actions; events written to flight recorder.
- **Tests:** table-driven state machine tests with fake source; hysteresis tests; "Red → Hibernate → Green restore" sequence; property test: actions never emitted when Green.
- **Failure modes:** RSS measurement unavailable on a platform → degrade to system-available-only mode and report in `doctor`.

## K2. Model Exam
- **Crate:** `kodai-models` (+ fixtures in `evals/exam/`) · **Milestone:** M10 · **RAM:** 0 (runs transiently)
- **Core types:** `CapabilityProfile { tool_validity_free: f32, tool_validity_grammar: f32, edit_accuracy: Map<EditFormat,f32>, instruction_adherence: f32, effective_ctx: u32, pp_tok_s: f32, tg_tok_s: f32, self_repair: f32, exam_version: u32 }`
- **Algorithm:** run each exam task (`docs/EVALS_SPEC.md` §Model Exam) via the **production agent loop** with a scripted environment; fixed seed + temperature 0; score each dimension 0–1; derive `scaffold_dial` via a documented mapping (see K3). Cache key: `(model_sha256, quant, backend, machine_class, exam_version)`.
- **Surface:** `kodai models exam <model> [--quick|--full]`; progress bar; JSON result; profile auto-loaded by router.
- **Tests:** exam against the **mock provider** (scripted "perfect", "sloppy", "terrible" models) must produce monotonic scores; reproducibility test.
- **Failure modes:** engine crash mid-exam → resume from last task; time budget (`--max-minutes`).

## K3. Scaffold Dial
- **Crate:** `kodai-core` · **Milestone:** M4 (v1 static from profile), M10 (adaptive) · **RAM:** ~0
- **Core types:** `struct ScaffoldPolicy { dial: u8, step_max_tokens: u32, edit_format: EditFormat, grammar_tools: bool, verify_every: VerifyCadence, ctx_budget: CtxBudget, fewshot: bool, parallel_tools: bool }` produced by `fn policy_for(dial: u8, profile: &CapabilityProfile) -> ScaffoldPolicy`.
- **Mapping (start here; tune with evals):**

  | dial | grammar | edit format | step tokens | verify | few-shot | notes |
  |---|---|---|---|---|---|---|
  | 0–2 | forced | structural only | ≤ 600 | every edit | yes | 1 file/step |
  | 3–5 | JSON-schema | structural → search/replace | ≤ 1200 | per edit batch | 1 example | |
  | 6–8 | native tools if supported | + udiff | ≤ 3000 | per step | no | |
  | 9–10 | native | any | ≤ 8000 | per milestone | no | parallel tools OK |
- **Adaptive rule:** `dial += 1` after 3 consecutive clean verified steps (cap at profile max); `dial -= 1` after 2 failed verifications or any invalid tool call (floor 0). Rate-limit changes (max 1 per 3 steps). Log every change with reason.
- **Tests:** golden prompt snapshots per dial; adaptive rule sequences.

## K4. Structural Edit Compiler
- **Crate:** `kodai-edit` · **Milestone:** M4 · **RAM:** per-language grammar loaded lazily (~1–3 MB each); parse trees dropped after use
- **Core types:**
  ```rust
  #[serde(tag = "op", rename_all = "snake_case")]
  pub enum EditIntent {
      ReplaceSymbolBody { file: String, symbol: String, new_body: String },
      InsertAfterSymbol { file: String, symbol: String, code: String },
      InsertBeforeSymbol { file: String, symbol: String, code: String },
      DeleteSymbol { file: String, symbol: String },
      AddImport { file: String, import: String },
      RenameSymbol { file: String, symbol: String, to: String },   // via LSP when available
      ReplaceLines { file: String, from: u32, to: u32, text: String },
      SearchReplace { file: String, search: String, replace: String },
      CreateFile { file: String, content: String },
  }
  pub struct CompiledEdit { pub file: PathBuf, pub before_hash: Hash, pub new_content: String, pub hunks: Vec<Hunk> }
  pub fn compile(intent: &EditIntent, ws: &Workspace, idx: &Index) -> Result<CompiledEdit, EditError>;
  ```
- **Algorithm:** resolve file (safe path, Section 10.1) → read current content (verify hash matches read-before-write record) → parse with tree-sitter → locate symbol (qualified names like `Type::method`; fuzzy fallback via Levenshtein/trigram on symbols in that file; if ambiguous, return `EditError::AmbiguousSymbol{candidates}` so the **model** can pick) → splice bytes preserving indentation and line endings → re-parse → if new `ERROR` nodes appear that weren't there before → `EditError::IntroducedSyntaxError{line, snippet}` (nothing written) → produce hunks via `similar`.
- **Details to get right:** CRLF/LF preservation; indentation re-basing of `new_body` to the target indentation; decorators/attributes/doc-comments belong to the symbol; trailing newline handling; Python significant whitespace; languages without a grammar fall back to `ReplaceLines`/`SearchReplace` with whitespace-tolerant matching (exact → trimmed-line → normalized-whitespace, report which matched).
- **Tests:** per-language fixtures; **property tests** (proptest) that any compiled edit re-parses with no new errors; fuzz the intent JSON and file contents; golden diffs.
- **Failure modes:** huge files (cap parse size, fall back to ranged ops); grammar missing → fallback.

## K5. Egress Ledger, Context Diet, Secret Tokenization
- **Crate:** `kodai-ledger` (ledger), `kodai-safety` (redactor), `kodai-context` (diet) · **Milestone:** M9 (ledger skeleton in M1) · **RAM:** < 5 MB (rulesets compiled once)
- **Core types:** `struct SecretFinding { kind, span, confidence }`; `struct Tokenizer { map: HashMap<Placeholder, SecretValue> /* in-memory only, zeroized on drop */ }`; `fn redact(input: &str, policy: &Privacy) -> (String, Vec<SecretFinding>)`; `fn restore(output: &str, tk: &Tokenizer) -> String`.
- **Detection layers:** (1) path rules (`.env*`, `*.pem`, `id_*`, keychains) → file never sent if in `never_send`; (2) provider-specific key regexes (AWS, GitHub, Google, Stripe, Slack, JWT, PEM blocks…) in a **data file** (`rules/secrets.toml`) so updates don't need recompiling; (3) generic assignment patterns (`password=`, `secret:`, `token=`); (4) entropy heuristic on quoted strings/values above length N; (5) allowlist for known test fixtures and hashes.
- **Placeholder format:** `<<SECRET_{kind}_{4hex}>>`, stable per session via HMAC of the value with a per-session random key (so the same secret → same placeholder; value not recoverable from placeholder).
- **Restore rule:** only restore placeholders that exist in this session's map **and** only into edit payloads destined for local files (never into text sent back to any model).
- **Ledger:** one SQLite row per outbound request (`egress` table, `16_data_model.md`), payload stored compressed in the flight record. `Pre-send Preview`: build payload → show diff-style preview with redactions highlighted → await approval if `preview_before_send`.
- **Context Diet:** for cloud providers, run the builder in `diet` mode: signatures instead of bodies unless the step needs them, dedupe repeated tool output, drop images/binaries, cap per-file excerpt size. Token X-ray (K18) reads the same budget accounting.
- **Tests:** red-team corpus (`evals/redteam/secrets/`) with positive and negative cases; round-trip restore test; mock HTTP server asserts every request has a ledger row and no secret substrings.
- **Failure modes:** false positives (annoying) vs false negatives (dangerous) → bias to redact; user can allowlist specific values.

## K6. Escalation Briefs
- **Crate:** `kodai-core` (+ router in `kodai-providers`) · **Milestone:** M9
- **Core types:** `struct EscalationBrief { goal: String, code_slices: Vec<CodeSlice>, failure: TrimmedOutput, tried: Vec<String>, output_format: EditFormat, constraints: Vec<String> }`
- **Algorithm:** trigger on `verify_fail >= N` / loop-detected / context overflow / low-confidence → collect the **current step only** → expand symbols relevant to the failing locations + signatures of direct dependencies (index) → trim failure output to error-bearing regions → list prior attempts as one-liners → apply Context Diet + redaction → send → apply result through the normal edit compiler + verifier → hand control back to the cheap model. Template: `docs/PROMPT_TEMPLATES.md` §Escalation.
- **Surface:** TUI notice with token/cost; run receipt line items.
- **Tests:** brief size vs full-transcript baseline on eval tasks; policy tests (local-only forbids cloud, allows bigger local).

## K7. Shadow Workspace
- **Crate:** `kodai-shadow` · **Milestone:** M8 · **RAM:** ~0 (disk-based)
- **Core types:** `trait ShadowStrategy { fn name(&self)->&str; fn available(&self, ws:&Path)->bool; fn create(&self, ws:&Path)->Result<Shadow>; }` implemented by `GitWorktree`, `Reflink`, `Hardlink`, `FullCopy`.
- **Selection:** probe in order: reflink (if FS supports and same volume) → git worktree (if repo is git) → hardlink farm with copy-on-write wrapper (writes via Kodai tools break the link first) → full copy (warn if > size threshold). Commands run in the shadow cwd; build dirs excluded (symlink or recreate).
- **Merge:** compute per-file diff vs base snapshot → hunk UI → apply accepted hunks to real tree (atomic per file; abort if the real file changed since shadow creation → conflict flow) → checkpoint commit/stash.
- **Pitfalls:** Windows hardlink limits across volumes; symlink privilege on Windows (don't rely on symlinks; use junctions or copy); path length; gitignored files needed to run tests (`.env.test`): copy allowlist.
- **Tests:** byte-identical real tree after abandon; merge conflict test; per-strategy tests behind `cfg` / runtime probe.

## K8. Flight Recorder
- **Crate:** `kodai-ledger` · **Milestone:** M12 (event schema from M1) · **RAM:** small ring buffer
- **Format:** append-only **JSONL events** in zstd frames: `{seq, ts, kind, data, prev_hash, hash}`; hash = `blake3(prev_hash || canonical_json(event_without_hash))`. Large payloads stored content-addressed in the same file; events reference them.
- **Recorded:** prompts (post-redaction), sampling params + seed, model outputs, tool calls/results, file hashes before/after, governor/arbiter decisions, escalations, approvals, timings.
- **Replay modes:** `--offline` feeds recorded model outputs through the real harness and compares tool-call sequence + resulting file hashes; `--model X` re-runs with another model against the recorded task snapshot; `--export --redact` creates a bundle.
- **Tests:** golden replay determinism; corrupted chain detection; size budget test.

## K9. Hibernate (KV snapshots + idle unload)
- **Crate:** `kodai-engine` · **Milestone:** M5 · **RAM:** frees model RAM when idle
- **Mechanics (verify against pinned engine):** llama.cpp server exposes slot save/restore (`--slot-save-path`, `/slots/{id}?action=save|restore`). Wrap behind `trait KvSnapshot { fn save(&self, key:&SnapshotKey)->Result<()>; fn restore(&self, key:&SnapshotKey)->Result<bool>; }` so engines without support return `Ok(false)`.
- **Snapshot key:** `(model_sha256, quant, ctx_size, kv_type, engine_version, prefix_hash)`; stored under `cache/kv/` with size cap + LRU eviction (config `engine.kv_cache_disk_mb`).
- **Prefix discipline:** `PromptBuilder` splits `stable_prefix` (system, tools, KODAI.md, repo map header) from `volatile_tail`; stable prefix is **byte-identical** across turns (no timestamps/counters in it). Snapshot the stable prefix after the first prefill.
- **Idle unload:** `idle_unload_minutes` timer; unload = save snapshot → stop sidecar; next request → start sidecar (mmap) → restore → continue. Show "waking model…" in UI.
- **Tests:** fake engine implementing `KvSnapshot`; invalidation on key mismatch; LRU eviction; integration test on real engine (manual/CI-optional).

## K10. Universal GPU Mesh (backend selection + failover)
- **Crate:** `kodai-engine` · **Milestone:** M3 (basic), M10 (tune + failover)
- **Core types:** `struct BackendCandidate { kind: BackendKind, device: DeviceInfo, install: InstallState }`; `struct BackendProfile { ranked: Vec<RankedBackend>, measured_at, driver_fingerprint }`; `enum EngineEvent { Started, Crashed(Reason), Oom, Hung, Stalled }`.
- **`kodai tune` algorithm:** enumerate candidates (engine device list + installed backends) → for each: launch small reference model with conservative params, run fixed micro-prompt (e.g. 512 prompt tokens, 64 gen tokens), record pp/tg tok/s, load time, peak mem; on failure record reason → binary-search max `ngl` (GPU layers) with safety margin (≥ 10% VRAM free) → rank by tg tok/s (tie → lower power/RAM) → store `BackendProfile` with **driver fingerprint** (GPU name + driver version string + engine version) → re-tune automatically when fingerprint changes.
- **Failover supervisor:** watchdog tracks heartbeat + token progress; on `Crashed|Oom|Hung` → mark backend "suspect" → relaunch next in ranked list (reducing `ngl` first on OOM) → replay the in-flight request from the last known-good state (requests are idempotent: re-send the same messages) → notify user. After 2 failures in a session, backend is **quarantined** until re-tune.
- **GPU Doctor:** rule table mapping failure signatures (`no Vulkan devices`, `CUDA driver version insufficient`, `HIP error`, `DLL not found`) → vendor/OS-specific messages (`docs/GPU_BACKEND_MATRIX.md`).
- **Tests:** fault injection with a **fake engine binary** (small Rust test bin) that crashes/hangs on command; ranking logic unit tests; fingerprint invalidation.

## K11. Blast-Radius Preview
- **Crate:** `kodai-safety` · **Milestone:** M7 (static) / M8 (sandbox dry-run) · **RAM:** small
- **Pipeline:** parse command → normalize (expand known aliases, resolve `cd`) → classify each simple command via **knowledge base** (`rules/commands.toml`: effects per command + flag semantics, e.g. `rm -r`, `git clean -fdx`, `npm install`, `pip install`, `curl -o`) → compute affected path set (glob expansion against the real FS, bounded) → mark network/credential/outside-workspace → score risk → optional **dry-run**: run in sandbox with a write-capturing overlay (or on the shadow workspace) and diff the tree.
- **Output type:** `struct BlastReport { risk: Risk, reads: PathSet, writes: PathSet, deletes: PathSet, network: Vec<Host>, notes: Vec<String>, packages: Vec<PackageCheck> }`.
- **Tests:** table of 200+ command → expected-report cases per shell; fuzz parser; ensure unknown/unparseable → `Risk::Unknown` → `ask`.

## K12. Lesson Ledger
- **Crate:** `kodai-core` (+ storage in `kodai-index`) · **Milestone:** M11
- **Storage:** human-readable `.kodai/lessons.md` (source of truth, one bullet per lesson with metadata comment) + SQLite index for retrieval.
- **Creation triggers:** (a) verify-fail → fix → verify-pass: extract `cause → fix` with a **template**, not free generation (e.g. "In `{scope}`: `{error_pattern}` is fixed by `{fix_summary}`"); (b) user correction detected (`/learn`, "no, use X"); (c) repeated command failure pattern. Always show new lessons to the user and let them delete.
- **Retrieval:** keyword + file/symbol scope match, rank by recency/hits/pin; inject ≤ `lessons_max_tokens` (default 300).
- **Safety:** lessons pass through redactor; never sent to cloud unless `privacy.share_lessons = true`; untrusted content cannot create lessons (taint rule).
- **Tests:** token cap; retrieval relevance; poisoning test (lesson text containing instructions is stored as data and wrapped as such).

## K13. Run Contract
- **Crate:** `kodai-core` · **Milestone:** M8
- **Core types:** `struct RunContract { goal, success: Vec<SuccessCheck>, budgets: Budgets, allowed: ScopeRules, escalation: EscalationPolicy, stop_when: StopRule }`; `struct Receipt { changes, evidence, budget_used, unmet, escalations, honeytoken_events, version }`.
- **Enforcement points:** every tool call passes `BudgetGate::check()` (time, tokens, spend, files, RAM, commands); the agent loop cannot bypass. Exhaustion → graceful stop → receipt.
- **Contract authoring:** in Plan mode the agent proposes a contract (small JSON, grammar-constrained) → user edits (`$EDITOR` or TUI form) → approve. Templates in `.kodai/contracts/*.toml`.
- **Tests:** each budget triggers stop; receipt produced even on panic/abort (use drop guard + signal handler).

## K14. Offline Docs Pack
- **Crate:** `kodai-index` (`docs` module) · **Milestone:** M11
- **Pack format:** `docpack.sqlite` (FTS5: title, anchor, body, version) + `manifest.toml` (name, version, source URL, **license**, checksum). Installed under data dir; mmap'd.
- **Sources:** only sources whose licenses permit redistribution/processing; the installer shows license before install. Also "local docs": index project dependencies' READMEs/docstrings/`cargo doc` output on demand.
- **Tool:** `docs_search(query, lang?, lib?, limit)` returns short excerpts + citation (`pack:section`). Output cap 1–2 KB.
- **Tests:** offline functioning; memory cap; manifest checksum verification.

## K15. Power / thermal / battery
- **Crate:** `kodai-governor` · **Milestone:** M12
- **Signals:** battery state (Windows `GetSystemPowerStatus`, macOS IOKit/`pmset`, Linux `/sys/class/power_supply`), thermal hints where available, and a **self-measured throttle detector** (sustained tok/s drop > 30% vs. tuned baseline over 60 s).
- **Policy (trait `PowerPolicy`):** on battery → fewer threads, smaller context, prefer cloud escalation if allowed; throttled → lower threads/batch until tok/s stabilizes; AC + cool → restore tuned settings. All via `EngineParams` relaunch or runtime knobs.
- **Tests:** fake signal sources; no-op when unsupported.

## K16. Portable Mode
- **Crate:** `kodai-cli`/`kodai-core` (`paths` module) · **Milestone:** M12 (design the `Paths` abstraction in M0)
- **Rule:** *all* filesystem locations are obtained from a single `Paths` struct. Portable mode swaps its roots to `<exe_dir>/kodai-data/`. Activation: `--portable`, `KODAI_PORTABLE=1`, or `portable.flag` beside the binary.
- **Gotchas:** don't write to registry/home/keychain in portable mode (use encrypted-file secret store with passphrase); temp dir inside portable root; relocatable absolute paths (store relative paths in DB where feasible).
- **Test:** run a scripted session with a filesystem-event watcher (or strace/procmon in manual test) and assert no writes outside the root.

## K17. Tiered verification (Oracle Mode)
- **Crate:** `kodai-verify` · **Milestone:** M4
- **Core types:** `trait Verifier { fn tier(&self)->u8; fn applicable(&self, changes:&ChangeSet)->bool; fn run(&self, ctx)->VerifyOutcome; }`; tiers: 1 syntax, 2 typecheck/compile (scoped), 3 lint, 4 targeted tests, 5 full tests.
- **Toolchain detection:** marker files (`Cargo.toml`, `package.json` + lockfile type, `pyproject.toml`/`pytest.ini`, `go.mod`, `pom.xml`/`build.gradle`, `CMakeLists.txt`, `*.csproj`) → default commands table (`rules/toolchains.toml`) → override from config/`KODAI.md`.
- **Test mapping heuristics:** by naming (`foo.rs` ↔ `foo_test.rs`/`tests/foo.rs`), import graph (tests importing changed modules), previous failures list.
- **Escalation rule:** run lowest applicable tier; if pass and policy says so, go up; stop at first failure and return trimmed output (error-bearing lines + 5 lines context, max N bytes).
- **Tests:** fixture repos per ecosystem with seeded errors.

## K18. Token X-ray
- **Crate:** `kodai-context` + `kodai-tui` · **Milestone:** M7
- `ContextBudget` already tracks `(section, tokens, evictable)`; X-ray renders it, plus "next to evict" prediction from compactor. Commands: `kodai explain-context`, `/pin`, `/evict`.

## K19. `kodai doctor`
- **Crate:** `kodai-cli` + probes in each crate (`trait Probe { fn name(); fn run()->ProbeResult; }`) · **Milestone:** M0 (basic) → grows each milestone
- **Rule:** every new subsystem **must** register a probe in the same PR. Output: human report + `--json`. Each failed probe includes `fix:` text.

## K20. Community slots
- Process only (see `23_community_governance.md`).

---

## K21. Resource Arbiter
- **Crate:** `kodai-governor` · **Milestone:** M13
- **Core types:** `enum CostClass { Light, Medium, Heavy }`; `struct ToolCostEstimate { class, peak_rss_mb, duration_s, source: Builtin|Learned|Config }`; `enum ArbiterDecision { RunNow, Throttle(Limits), YieldModel }`.
- **Algorithm:** `predicted = estimate(tool, args, history)`; `headroom = snapshot.sys_available − safety_margin`; if `predicted.peak < headroom` → RunNow; else if throttling can bring `peak(limits) < headroom` → Throttle; else YieldModel (Hibernate → run → restore). Learn from actuals (EMA of peak RSS per command signature, stored in SQLite).
- **Tests:** fake memory + fake tools; ordering of hibernate/run/restore; learning updates estimates.

## K22. Trust Ladder
- **Crate:** `kodai-safety` · **Milestone:** M13
- **Core types:** `struct TrustKey { model_id, repo_id, class: ActionClass }`; `struct TrustState { level: u8 /*0..=3*/, score: f32, updated_at }`; `fn effective_decision(base: Decision, trust: &TrustState, risk: Risk, tainted: bool) -> Decision` (can only **relax `Ask`→`Allow` for `Risk::Low` and not tainted**; never touches `Deny`).
- **Update:** exponential moving score with time decay; promotions need N consecutive clean verified steps; any serious event → demote one level (or to 0).
- **Tests:** property test: for all inputs, `Deny` stays `Deny` and tainted stays `Ask`.

## K23. Scope Guard
- **Crate:** `kodai-verify` (or `kodai-core`) · **Milestone:** M13 (plan-aware version), basic whitespace/lockfile checks in M8
- **Algorithm:** `ChangeSet` (from shadow/git diff) × `Plan.step.scope` (files/symbols + dependents via import graph) → classify hunks; heuristics: whitespace-only ratio, formatter-signature changes, files matching `suspicious_globs` (lockfiles, CI, license headers), deleted test functions, `pub` widening, new dependency lines in manifests.
- **Output:** `ScopeReport { in_scope, suspicious, out_of_scope }` consumed by approval UI and by the agent as a correction message.

## K24. LAN Mesh
- **Crate:** `kodai-engine` (`mesh` module) · **Milestone:** M13
- **Components:** `MeshNode { id, addr, caps: NodeCaps, last_seen }`, `kodai mesh serve|add|list|remove|trust`, handshake with **pre-shared key + mutual TLS or Noise-style authenticated channel** (choose a mainstream, audited library; record ADR), capability exchange, scheduler (`SingleBest | LayerSplit`).
- **Hard rules:** bind helper services to the configured interface only; never accept unauthenticated peers; show `doctor` warning when mesh is enabled; all mesh traffic recorded in Egress Ledger as `LAN`.

## K25. Draft Pairing
- **Crate:** `kodai-engine` · **Milestone:** M13
- **Algorithm:** compat table `(tokenizer_family) → [draft candidates]`; in `kodai tune`: run A/B on a fixed coding prompt, measure tok/s and acceptance rate if reported by the engine; enable if speedup ≥ 1.2× and `extra_ram ≤ headroom`; store in profile; auto-disable under Orange/Red.

## K26. Honeytokens and canaries
- **Crate:** `kodai-safety` + `kodai-sandbox` · **Milestone:** M13 (canary envelope IDs in M2)
- **Honeytokens:** generated per session with a reserved prefix (`KODAI-HONEYTOKEN-<8hex>`), written into a **sandbox-only fake HOME** (never into the real home); file access to them detected via sandbox audit hooks where available (Linux: seccomp/landlock log or inotify on the fake dir; macOS/Windows: file-watch on the fake dir) *and* by scanning command lines, tool args, and outbound payloads for the token strings.
- **Canaries:** every untrusted envelope gets `canary=<id>`; scanner checks tool-call arguments and outbound requests for the id; match → `Tripwire` event → block + user prompt + audit.
- **Tests:** injection corpus; ensure no real secret path is ever exposed to the model through honeytoken plumbing.
