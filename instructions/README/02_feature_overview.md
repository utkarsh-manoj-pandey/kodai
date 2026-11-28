# 2. Feature overview

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

### 2.1 Core agent

- Autonomous agent loop: **plan, act, observe, verify, repair, finish**.
- Three autonomy modes: **Plan** (read-only), **Ask** (approve each risky action), **Auto** (sandboxed autonomy within budgets).
- Task decomposition into small steps with tiny, focused contexts.
- Session persistence, resume, rewind to checkpoint, and full undo.
- Headless mode for CI and scripting; interactive TUI for humans.
- Project instruction files: `KODAI.md` (also reads `AGENTS.md`).

### 2.2 Model-agnostic provider layer

- **Local:** embedded or sidecar llama.cpp; external local servers (Ollama, LM Studio, llama.cpp server, vLLM).
- **Cloud:** any OpenAI-compatible endpoint (OpenAI, OpenRouter, Groq, Together, DeepSeek, Mistral, and more), plus native Anthropic and Gemini adapters.
- Per-model **capability profiles** that tune prompts, edit formats, context budgets, and step sizes.
- **Routing and escalation** between models, with cost and privacy policies.
- Streaming, retries, backoff, rate-limit handling, fallbacks, token and cost accounting.

### 2.3 Code intelligence

- Tree-sitter parsing for repo maps, symbol indexing, and structural edits.
- LSP client for diagnostics, go-to-definition, references, rename.
- Ripgrep-class search (gitignore-aware, fast, low memory).
- Git integration: checkpoints, diffs, branches, blame, undo.

### 2.4 Safety

- Workspace confinement, protected paths, OS-level sandboxing per platform.
- Structured command parsing with allow/ask/deny tiers.
- Default-deny network for executed commands; local-only mode.
- Prompt-injection defenses, secret redaction, keychain-stored credentials.
- Budgets, loop detection, kill switch, append-only audit log.

### 2.5 Ecosystem

- MCP client (reuse the existing tool ecosystem).
- Python plugin layer (out-of-process), WASM plugin layer (sandboxed), hooks, skills, subagents (capped).
- LSP/ACP-style editor integration (later milestone).
