# Kodai Architecture

> This document is a living overview. The complete specification lives in [`instructions/README/04_architecture.md`](../instructions/README/04_architecture.md).

Kodai is structured as a modular Rust workspace (`crates/*`) with a strict separation of concerns:

- **`kodai-cli`** — Binary entrypoint (`kodai`), CLI argument parsing, `doctor` diagnostics, and command dispatch.
- **`kodai-core`** — Core foundations: `Paths` abstraction, layered `Config` loader with safety-floor enforcement, and bounded `tracing` logging with redaction.
- **`kodai-providers`** — `LlmProvider` trait and backends (OpenAI-compatible, Anthropic, Gemini, local engine) *(M01+)*.
- **`kodai-safety` / `kodai-sandbox`** — Permission engine, structural command parser, path confinement, OS sandboxing *(M02, M06)*.
- **`kodai-engine` / `kodai-models`** — Managed local inference sidecar (`llama.cpp`), hardware detection, Model Exam *(M03, M10)*.
- **`kodai-context` / `kodai-edit` / `kodai-index` / `kodai-verify`** — Small-model scaffolding, tree-sitter edit compiler, SQLite symbol index, tiered verification *(M04)*.
- **`kodai-governor` / `kodai-shadow` / `kodai-ledger`** — RAM Governor, Shadow Workspace, hash-chained audit & egress ledgers *(M05, M08, M09)*.
- **`kodai-tools` / `kodai-mcp` / `kodai-plugins` / `kodai-tui` / `kodai-testutil`** — Built-in tools, MCP client, Python/WASM plugins, `ratatui` TUI, and test utilities.
