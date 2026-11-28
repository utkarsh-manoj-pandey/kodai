# M01 — Provider layer + minimal agent loop (OpenAI-compatible)

**Goal:** `kodai run "<task>"` can complete a simple multi-file task against any **OpenAI-compatible** endpoint (Ollama / LM Studio / llama.cpp server / OpenRouter / OpenAI-style cloud), with streaming, retries, cancellation, minimal tools, approval prompts, and git (or snapshot) checkpoints with `kodai undo`.

**Read first:** `04_architecture.md` (§4.3 loop, §4.4 traits), `05_provider_layer.md`, `09_tools.md`, `docs/PROMPT_TEMPLATES.md`, `10_safety_security.md` §10.1 (preview only; hardening is M02).

## Deliverables
1. **`kodai-providers`**
   - Types: `Message{role, content, tool_calls?, tool_call_id?}`, `ToolSpec`, `CompletionRequest`, `StreamEvent::{TextDelta, ToolCallDelta, Usage, Done, Error}`, `ProviderError` (rate-limit, auth, network, bad-request, server, cancelled), `CapabilityProfile` (static for now).
   - `trait LlmProvider` per `04_architecture.md`.
   - **`OpenAiCompatProvider`**: `reqwest` (rustls) + SSE streaming parser (write a small, tested parser; handle `data: [DONE]`, partial chunks, keep-alive comments), tool-calling deltas assembly, `Retry-After`, exponential backoff with jitter, request timeout vs. idle-stream timeout, **cancellation** via `CancellationToken`.
   - **`MockProvider`** in `kodai-testutil`: scripted responses (including tool calls, malformed output, delays, errors) for deterministic tests.
   - Token counting: conservative estimator (`chars/3.5`-style, flagged approximate) behind `count_tokens`.
2. **`kodai-tools`** (v0): `list_dir`, `read_file` (range + size cap), `search` (use the `ignore` + `grep-searcher`/`regex` family or `ripgrep` library crates; gitignore-aware; streaming, result cap), `edit` (search/replace with exact → whitespace-tolerant matching), `write_file`. All declare JSON schema + risk class.
3. **`kodai-core` agent loop v0** per §4.3: build messages → complete → parse tool calls → permission check (v0: simple allow-list/ask) → execute → observe → repeat; stop on `finish` tool or step limit. System prompt from `docs/PROMPT_TEMPLATES.md` (stable prefix). Untrusted-data envelopes for tool output **from day one** (even though hardening comes later).
4. **Approval UX (plain terminal):** show the proposed action (diff for edits, command for shell if any), prompt `[y]es / [n]o / [a]lways this session / [e]xplain`. Non-interactive mode: `--yes-policy <file>` or deny.
5. **Checkpoints:** before the first write of a run, create a checkpoint:
   - If workspace is a git repo: use the **`git` CLI via argv** (not a shell) to create a checkpoint (stash-like commit on a hidden ref such as `refs/kodai/checkpoints/<id>`, without touching the user's branch/index). Record in `checkpoints` table.
   - If no git: content-addressed snapshot store under `.kodai/snapshots/` for files the run modifies.
   - `kodai undo [--to <id>]` restores. Test thoroughly (dirty tree, untracked files, deleted files).
6. **Session store** (JSON file or SQLite; keep simple): messages + tool calls, so `kodai session list|resume` works in a basic form.
7. **CLI:** `kodai run "<task>" [--provider NAME] [--model M] [--max-steps N] [--mode ask|plan] [--json]`, `kodai undo`, `kodai session list|resume`.
8. Doctor probes: provider reachability (opt-in `kodai doctor --providers`), git presence.

## Tool-call robustness (important for small models later)
- Accept both native `tool_calls` and a fallback **JSON-in-text** format (`{"tool":..., "args":...}`) parsed from the assistant content; tolerate code fences and trailing prose.
- Validate args against the tool's JSON schema; on failure return a **precise** error message to the model (what field, what was expected), counted against a retry cap.

## Tests
- SSE parser: chunk boundaries, multi-line data, malformed JSON, `[DONE]`.
- Provider: retry/backoff with a local mock HTTP server (e.g., `wiremock`/`httpmock` or a tiny hyper test server); cancellation mid-stream; 429 with `Retry-After`.
- Agent loop with `MockProvider`: happy path edit; invalid tool args → repair; step limit; user denial; cancellation.
- Edit tool: whitespace tolerance, CRLF files, no-match error text, multiple-match error.
- Checkpoint/undo: dirty working tree, untracked, deleted, binary, non-git dir.
- Integration (manual or CI-optional): run against local Ollama/LM Studio and one cloud API; record results in `docs/MANUAL_TESTS.md`.

## Definition of Done
- [ ] Complete "rename function across 3 files and update tests" task on a fixture repo with a real small model **or** the mock; undo works.
- [ ] CI green on 3 OSes; no unbounded buffers (document caps: max tool output, max file read, max stream buffer).
- [ ] `PROGRESS.md` updated, ADRs for: git-CLI-vs-library, SSE parser choice, token estimator.

## Pitfalls
- Providers differ on tool-call delta formats and `finish_reason`; normalize in one place.
- Windows: spawn `git` with proper quoting via argv (no `cmd /c`); handle `core.autocrlf` effects in diffs.
- Don't let tool outputs flow into prompts unbounded; cap + smart truncation (head/tail/errors).
- Keep the system prompt prefix **stable** now (K9 will depend on it).

## Out of scope
Local engine, sandboxing, TUI, repo map, structural edits.
