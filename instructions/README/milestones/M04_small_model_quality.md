# M04 — Small-model quality: index, repo map, structural edits, planner, tiered verification

**Goal:** make a 3B–7B local model *reliably* useful on well-scoped tasks by moving intelligence into the harness. This is the milestone that decides whether Kodai is good.

**Read first:** `07_small_model_scaffolding.md`, `08_context_and_memory.md`, `03c` (K3, K4, K17), `docs/PROMPT_TEMPLATES.md`, `docs/EVALS_SPEC.md` (KodaiBench-mini).

## Deliverables

### 1. Index (`kodai-index`)
- SQLite (WAL, `mmap_size` set, small `cache_size`), schema from `16_data_model.md` (`files`, `symbols`, `imports`, `fts_files`).
- **Incremental indexing:** walk with `ignore` (gitignore + `.kodaiignore`), hash files (blake3), only re-parse changed files; file watcher (`notify`) with debounce; **pausable/throttled** (hook for K1); bounded work queue; skip huge/binary files (configurable caps).
- Tree-sitter extraction of symbols/signatures/imports per language. **Feature-gate each grammar** (`lang-rust`, `lang-python`, `lang-js`, `lang-ts`, `lang-go`, `lang-java`, `lang-c`, `lang-cpp`, …). Default build includes a small set; document binary-size cost per grammar. Load lazily.
- Queries: `symbols_in_file`, `find_symbol(name, fuzzy)`, `dependents_of(file|symbol)`, `fts_search`.

### 2. Repo map + retrieval (`kodai-context`)
- `RepoMap::render(budget_tokens, focus: &Focus) -> String` (signatures only, tree-shaped, ranked by: goal keyword match, recently touched, import-graph proximity to focus files, optional PageRank-style centrality; deterministic tie-breaks for prefix stability).
- Tools: `read_symbol`, `read_range`, `search_symbols`, `find_references` (index-based; LSP later).
- **Context budgeter:** `ContextBudget` with per-section caps (§8.1); every section tracks `(tokens, evictable)`; builder never exceeds `ctx − reserve_for_output`.
- **Compaction:** summarize old turns into "memory notes" using the model (small prompt) or a deterministic fallback (drop stale tool outputs, keep one-line results + decisions/constraints + unresolved errors). Always keep goal + plan verbatim.
- **Smart truncation:** head + tail + error-bearing regions with explicit "… N lines omitted …".

### 3. Structural Edit Compiler (`kodai-edit`) — K4
- Implement per `03c` K4: `EditIntent` enum, `compile()`, fuzzy symbol anchoring with candidate lists, indentation re-basing, CRLF/LF preservation, **pre-flight re-parse** rejecting newly introduced syntax errors, fallbacks (`ReplaceLines`, whitespace-tolerant `SearchReplace`) for languages without grammar.
- Grammar-constrained **JSON schema** for the intent DSL (`docs/PROMPT_TEMPLATES.md`).
- Present edits as diffs in approval UI (hunks via `similar`).

### 4. Planner + step executor (`kodai-core`)
- Planner prompt → JSON checklist `[{id,title,files[],symbols[],verify}]` (grammar-constrained). Cap steps (≤ 12). Re-plan on blocked steps.
- **Per-step fresh context**: goal + plan + current step + only the retrieved snippets for that step + lessons (later) + minimal history summary.
- Self-repair loop with caps and **progressively more explicit** error context; hand-off hook for escalation (M09).

### 5. Tiered verification (`kodai-verify`) — K17
- `Verifier` trait + tiers 1–5; toolchain detection table (`rules/toolchains.toml`); test mapping heuristics; override via config/`KODAI.md`.
- Output trimming to error-bearing lines (compiler diagnostics parsing for rustc/tsc/pytest/go where cheap: file:line:message).
- Verification results fed back as a structured `VerifyReport` (not raw dumps).

### 6. Capability profiles + prompt families + Scaffold Dial v1 — K3
- Profile TOML loader; `policy_for(dial, profile)`; per-family prompt templates (Qwen, DeepSeek, Llama, Mistral, Gemma, Phi, generic) using the model's own chat template where possible.
- Few-shot examples (token-capped) injected only at low dial.
- Output sanitation: strip `<think>…</think>`-style reasoning blocks (keep for logs, not for parsing), fences, chatter; tolerate known quirks.

### 7. KodaiBench-mini v0 (`evals/kodaibench-mini/`)
- At least **10 tasks** across Rust, Python, JS/TS (spec in `docs/EVALS_SPEC.md`), each with fixture repo, task text, and automatic check script. Runner: `kodai eval run --suite mini --model <profile>` producing a JSON + Markdown report (pass rate, tokens, wall time, peak RSS).

## Tests
- Index: incremental update correctness, deletions/renames, gitignore behavior, huge-file skipping.
- Repo map determinism (same input → same bytes) — required for K9 prefix stability.
- Edit compiler: per-language fixtures; proptest "no new syntax errors"; fuzz; CRLF; tabs vs spaces; Python indentation; ambiguous symbols; fallback ops.
- Verifier detection on fixture repos for each ecosystem; trimming tests.
- Planner/executor with `MockProvider` scripted (including garbage output) — loop must recover or fail cleanly.
- **Eval run** with a real 7B model; record baseline in `docs/benchmarks/baseline.md` (hardware, model, quant, backend, numbers).

## Definition of Done
- [ ] KodaiBench-mini runs end-to-end; baseline published; **no crash/hang** on any task.
- [ ] Edit application failure rate (invalid intent/patch) < 5% of attempted edits on the 7B baseline (target; report actual).
- [ ] Index of a 50k-file repo stays within the memory target (§12.1) and incremental re-index < 1 s for a single changed file (target).
- [ ] `PROGRESS.md` updated; ADRs: grammar set, tokenizer estimator, repo-map ranking.

## Pitfalls
- Tree-sitter node kinds differ per language: keep per-language query files (`queries/<lang>/symbols.scm`) rather than ad-hoc code.
- Don't include volatile data (timestamps, counters) in the stable prompt prefix (K9).
- Model "thinking" tokens can blow context; budget for them or disable per profile.
- Keep everything streaming/bounded when reading large files.

## Out of scope
LSP, routing/escalation, Model Exam, adaptive dial (M10), Lesson Ledger (M11).
