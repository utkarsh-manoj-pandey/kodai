# M11 — Ecosystem: MCP, LSP, Python SDK, WASM, hooks, skills, subagents, Lesson Ledger, Docs Pack

**Goal:** extend Kodai without bloating the core or weakening safety.

**Read first:** `15_extensibility.md`, `10_safety_security.md` §10.5, §10.8, `03c` (K12, K14).

## Deliverables
1. **MCP client (`kodai-mcp`):** stdio transport (+ HTTP if mature); use an official/maintained Rust SDK if available **after verifying maturity**, else a minimal client behind a trait. Trust prompts (show command, args, env, tools), per-server permissions, response caps + schema validation, **untrusted envelope** for all results, taint marking.
2. **LSP client:** lazy start per language, **idle kill**, capped concurrently-alive servers (default 1–2), diagnostics/definition/references/rename/hover tools; server discovery table (`rules/lsp.toml`) with install hints (never auto-install without approval).
3. **Python plugin layer:** `python/kodai_sdk` (decorators, manifest, JSON-RPC-over-stdio or MCP server helper); `kodai plugin install|list|remove|run`; plugins run **sandboxed** (M06), lazily, killed on idle; no network/secrets by default; manifest declares permissions that the user approves. Sample plugins (line counter, changelog helper). **Kodai works fully without Python installed.**
4. **WASM plugins (feature-gated):** `wasmtime` (or lighter) with WASI capability limits, memory/time limits; sample plugin; document binary-size cost; default build may exclude it.
5. **Hooks:** `pre_tool`, `post_tool`, `pre_edit`, `post_edit`, `on_verify_fail`, `on_session_start/end`; sandboxed execution; pre-hooks may block; hooks cannot widen permissions.
6. **Skills:** Markdown recipes (`.kodai/skills/*.md` + optional scripts) loaded on demand; skill index shown to model as one-liners only (token cap).
7. **Subagents:** isolated sub-contexts with capped concurrency (config; default max 1–2), governed by RAM Governor; results summarized back to parent.
8. **Lesson Ledger (K12)** and **Offline Docs Pack (K14)** per `03c`.
9. `KODAI.md`/`AGENTS.md` trust handling (diff prompt on change).

## Tests
- MCP: malicious server fixtures (huge responses, schema violations, prompt-injection text) → capped, validated, enveloped, tainted.
- LSP: lifecycle (start/idle-kill/restart), crash recovery, memory cap tests.
- Plugin sandbox tests (attempt FS/network escape from sample plugin → blocked).
- Lessons: token cap, retrieval relevance, poisoning test; docs pack offline + memory cap.
- Hooks: block/annotate semantics; cannot escalate permissions (property test).

## Definition of Done
- [ ] Sample Python plugin + sample WASM plugin run sandboxed on all OSes.
- [ ] LSP-backed rename works for at least Rust + TypeScript + Python fixtures.
- [ ] Idle RSS target still met (no always-on background servers).
- [ ] `PROGRESS.md` updated.

## Pitfalls
- MCP servers are arbitrary code: trust model must be explicit and conservative.
- LSP servers are RAM-hungry (rust-analyzer, tsserver, jdtls): arbitrate with K1; allow disabling.
- Python plugin environments: never `pip install` implicitly; ask.

## Out of scope
Editor bridge (M12).
