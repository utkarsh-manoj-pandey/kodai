# 15. Extensibility: MCP, Python, WASM, hooks

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

### 15.1 MCP client

- Support MCP over stdio (and HTTP where applicable) using the official Rust SDK if mature, otherwise a minimal in-house client behind a trait.
- Trust model: explicit approval per server; show command, env, and tools; tools inherit permission rules; responses are untrusted, schema-validated, length-capped.

### 15.2 Python layer (optional, out-of-process)

Python is **not** part of the core, which keeps the core small, packaging simple, and RAM low. Python is used for:

- **Plugins:** custom tools written in Python, exposed via **MCP** or a small JSON-RPC-over-stdio protocol. A `kodai-py` SDK provides decorators and a manifest.
- **Eval harness and benchmarking** (`/evals`, `/python/kodai_eval`).
- **Research/experiments:** optional embedding/reranker integrations, notebooks.

Rules: plugins spawn lazily, run under the sandbox, have no network/secrets by default, and are killed when idle. Kodai works fully without Python installed.

```python
# Example plugin using the planned kodai-py SDK (illustrative)
from kodai_sdk import plugin, tool

@plugin(name="line-counter", version="0.1.0", permissions=["fs.read:workspace"])
class LineCounter:
    @tool(description="Count lines in a file")
    def count_lines(self, path: str) -> int:
        with open(path, "rb") as f:
            return sum(1 for _ in f)
```

### 15.3 WASM plugins

Run via `wasmtime` (or a lighter runtime) with **capability-based** access (WASI) and strict memory/time limits. Ideal for portable, safe community tools without a Python dependency. Feature-gated to protect binary size.

### 15.4 Hooks

Pre/post events (`pre_tool`, `post_tool`, `pre_edit`, `post_edit`, `on_verify_fail`, `on_session_start/end`) can run user scripts (sandboxed). Hooks can **block** (pre-hooks) or annotate. Hooks cannot widen permissions.

### 15.5 Skills

Reusable, shareable task recipes (Markdown + optional scripts): for example, "add a REST endpoint", "migrate tests to pytest", "write changelog." Loaded on demand to save context.

### 15.6 Subagents

Isolated sub-contexts for parallelizable or noisy subtasks (search, test triage). **Hard-capped** by the RAM Governor and config.

### 15.7 Editor integration (later)

Expose Kodai via an editor protocol (LSP-style / ACP-style) and a thin VS Code/JetBrains/Neovim bridge. Core remains headless-capable.
