# Kodai Architecture

> This document is a living overview. The complete specification lives in [`instructions/README/04_architecture.md`](../instructions/README/04_architecture.md).

Kodai is structured as a modular Rust workspace (`crates/*`) with a strict separation of concerns:

- **`kodai-cli`** — Binary entrypoint (`kodai`), CLI argument parsing, `doctor` diagnostics, local engine/model management, eval/memory harnesses, and command dispatch.
- **`kodai-core`** — Core foundations: `Paths` abstraction, layered `Config` loader with TOML deep-merge and safety-floor enforcement, bounded `tracing` logging with automatic secret redaction, `PromptBuilder`, K3 `ScaffoldPolicy` v1, redacted `SessionStore`, and `AgentLoop`.
- **`kodai-providers`** — `LlmProvider` trait and OpenAI-compatible streaming backend with bounded SSE parsing *(native Anthropic and Gemini scheduled for M09)*.
- **`kodai-safety` / `kodai-sandbox`** — Permission engine, structural command parser, path confinement, taint tracking, secret redaction, kill switch, and process-tree kill trees *(full OS-level sandboxing scheduled for M06)*.
- **`kodai-engine` / `kodai-models`** — Managed local inference sidecar (`llama-server`), hardware detection + `gpu_doctor.toml`, GGUF parser, topology-aware memory recommender, SQLite model registry, resumable model puller, and K9 `KvCacheStore`/`LlamaSlotKvSnapshot` *(CUDA/HIP/SYCL backends and K2 Model Exam scheduled for M10)*.
- **`kodai-context` / `kodai-edit` / `kodai-index` / `kodai-verify`** — Deterministic `RepoMap`, context budget/compaction, tree-sitter K4 Structural Edit Compiler, SQLite WAL/mmap/FTS5 symbol index (5 feature-gated grammars), and K17 tiered verification.
- **`kodai-governor` / `kodai-shadow` / `kodai-ledger`** — K1 RAM Governor state machine, git/non-git checkpoint & undo manager, and SHA-256 hash-chained audit log *(full Shadow Workspace & Run Contract in M08; Egress Ledger in M09)*.
- **`kodai-tools`** — Built-in workspace, index, structural edit, and `verify` tools unified on `kodai_safety::Workspace`.
- **`kodai-mcp` / `kodai-plugins` / `kodai-tui`** — Workspace crate stubs *(scheduled for M07 TUI and M11 ecosystem)*.
- **`kodai-testutil`** — Scripted `MockProvider` for deterministic tests and harness runs.
