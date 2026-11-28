# 21. Rules for the AI coding assistant building this repo

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

**Read this section before every session.**

### 21.1 Process rules
1. **One milestone at a time.** Never implement features from later milestones "while you're there."
2. **Plan first.** Before coding, output a short plan listing files you'll create/modify and tests you'll write. Ask the human only in the situations listed in `00_START_HERE.md` §4.3 (or when in STEP-BY-STEP mode).
3. **Small, reviewable changes.** Prefer many small commits/PRs over one giant one. Each commit builds and passes tests.
4. **Tests ship with code.** No feature without unit/integration tests. Safety-relevant code needs adversarial/property tests.
5. **Never invent APIs or crates.** If unsure a crate/function exists, check docs or ask. Do not hallucinate dependency names or versions.
6. **Ask before adding a dependency** not already listed. State: purpose, license, maintenance status, binary-size/RAM impact, and alternatives.
7. **If requirements conflict** (for example, a feature would blow the RAM budget), stop and surface the trade-off; do not silently pick.

### 21.2 Code rules (Rust)
- `#![forbid(unsafe_code)]` in all crates **except** explicitly-approved FFI/sandbox modules (isolate and document each `unsafe` block with a safety comment).
- No `unwrap()`/`expect()` in non-test code (use `?` with `thiserror`/`anyhow` appropriately; `anyhow` only at binary edges).
- `cargo fmt` and `cargo clippy -- -D warnings` must pass.
- Keep modules focused (aim < 500 lines per file); public APIs documented with `///`.
- Use **bounded** channels and streaming; never unbounded buffers for external data.
- Platform-specific code lives behind `#[cfg(...)]` in dedicated modules with a shared trait; add a **fallback implementation** that returns a clear "unsupported" capability rather than panicking.
- Treat all external input (model output, files, network, subprocess output, config) as untrusted; validate at boundaries.
- Errors must be actionable: what happened, why, what to try.
- Never log secrets; use the redaction layer.
- Prefer argv-based process spawning; never build shell strings from untrusted parts.

### 21.3 Cross-platform rules
- Every feature must be considered for Windows, macOS, and Linux **at design time**. If a behavior differs, document it and expose it through `capability_report()`/`doctor`.
- No hard-coded path separators; no assumptions about shells; use the `Path`/`PathBuf` APIs and normalization helpers.
- Add or update CI fixtures for line endings, long paths, spaces/Unicode in paths, and case sensitivity.

### 21.4 Low-RAM rules
- Before adding any in-memory cache or collection, state its **maximum size** and how it is bounded.
- Prefer streaming/mmap/lazy loading.
- Any PR that increases idle RSS or binary size by > 5% must explain why in the description.

### 21.5 Safety rules
- Safety enforcement lives in **code/OS**, never only in prompts.
- When in doubt, default to **deny/ask**.
- Never weaken a permission/sandbox default without explicit human approval and a documented rationale.

### 21.6 Definition of Done (per task)
- [ ] Builds on Linux, macOS, Windows (CI green)
- [ ] Tests added/updated and passing
- [ ] fmt + clippy clean
- [ ] Docs/comments updated; CHANGELOG entry
- [ ] No new unbounded memory growth; benchmarks/RSS checked if relevant
- [ ] Safety implications reviewed and noted in the PR description

### 21.7 Communication style
- Be concise. Summarize what changed, what was tested, and what's next.
- Flag uncertainties and assumptions explicitly.
- If you can't run something (for example, no GPU available), say so and provide a manual test procedure.
