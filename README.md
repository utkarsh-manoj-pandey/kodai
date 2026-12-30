# Kodai

> **A low-RAM, model-agnostic, cross-platform autonomous coding agent written in Rust.**
> Runs on modest hardware. Talks to any local or cloud model. Uses any GPU.

![License: MIT](https://img.shields.io/badge/license-MIT-green)
![Status: alpha (M00–M05 implemented)](https://img.shields.io/badge/status-alpha%20(M00--M05)-blue)
![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux-blue)

**Status:** Active development (`v0.1.0`, **M00–M05** implemented with hardware/live-provider gaps tracked in [`docs/MANUAL_TESTS.md`](docs/MANUAL_TESTS.md); **M06 OS Sandbox** is next). The full design and milestone spec live in [`instructions/README/`](instructions/README/00_START_HERE.md).

## The motto
1. **LOW RAM** — the agent itself stays tiny (targets: idle < 40 MB, active < 120 MB, binary < 25 MB stripped).
2. **CROSS-PLATFORM** — Windows, macOS, Linux (x86_64 + ARM64).
3. **ANY GPU** — NVIDIA, AMD, Intel, Apple, or anything with a working Vulkan driver; CPU always works.

Non-negotiables: safety enforced in code/OS (not only in prompts), **no telemetry**, **MIT license**.

## What is built today (M00–M05)
- **Core CLI & agent loop** (`kodai-cli`, `kodai-core`, `kodai-providers`): streaming OpenAI-compatible + managed local `llama-server` providers, retry/backoff/cancellation, UTF-8-safe SSE decoding, `PromptBuilder` K9 prefix discipline (`KODAI.md` / `AGENTS.md` + `RepoMap`), K3 `ScaffoldPolicy` v1, deterministic compaction, full `Config.budget` enforcement, and `KillSwitch` (`Ctrl+C` / `kodai stop`).
- **Safety core v1** (`kodai-safety`, `kodai-sandbox`, `kodai-ledger`): unified `kodai_safety::resolve` path confinement & `rules/protected_paths.toml` (including `.env*`, `.git`, `.kodai`, `kodai.toml`), TOCTOU-hardened `O_NOFOLLOW` opens, read-before-write SHA-256 verification, atomic writes, TOML permission rules + taint tracking, hardened bash/PowerShell/cmd structural command parser, secret redaction (including automatic log redaction), Unix process-group (`PR_SET_PDEATHSIG` on Linux) / Windows Job Object kill trees, and SHA-256 hash-chained append-only audit log (`kodai audit show/verify`).
- **Managed local inference** (`kodai-engine`, `kodai-models`): `llama-server` sidecar supervisor using `--api-key-file`, hardware probing + `rules/gpu_doctor.toml` (`kodai doctor --gpu`), bounded GGUF v1–v3 metadata reader, unified-memory-aware recommender, SQLite model registry (`kodai.db`), resumable SHA-256-verified model puller, and `kodai tune`.
- **Small-model quality** (`kodai-index`, `kodai-edit`, `kodai-context`, `kodai-verify`, `kodai-tools`): SQLite WAL/mmap/FTS5 symbol index with 5 feature-gated tree-sitter grammars (Rust, Python, JS, TS/TSX, Go), K4 Structural Edit Compiler (AST rename, pre-flight syntax checks, CRLF/indent preservation), deterministic `RepoMap`, K17 tiered verifier (`verify` tool), and KodaiBench-mini v0 (`evals/kodaibench-mini/`).
- **RAM Governor & Hibernate** (`kodai-governor`, `kodai-engine::kv_cache`): K1 pressure state machine with hysteresis and bounded history, K9 disk-capped LRU KV snapshot store (`/slots/{id}?action=save|restore`), `IdleUnloader`, and continuous 100 ms RSS regression gate (`kodai eval mem`).
- **Checkpoints & undo** (`kodai-shadow`): git-CLI checkpoints (preserving `.env`, `node_modules/`, `.venv/`, and all gitignored files on `kodai undo`) plus bounded non-git fallback snapshots.

## Current gaps & upcoming milestones
- **M06 (next):** OS-level sandbox (`Landlock`/`seccomp`/`bubblewrap`, macOS Seatbelt, Windows restricted token/AppContainer, container mode, local allow-list egress proxy) + sandboxed `shell`/`run_tests` tools.
- **M07–M13:** `ratatui` TUI, Blast-Radius Preview & Token X-ray (`M07`), Shadow Workspace & Run Contract (`M08`), native Anthropic/Gemini providers, Egress Ledger & Escalation Briefs (`M09`), CUDA/HIP/SYCL & Model Exam (`M10`), MCP/LSP/plugins (`M11`), Flight Recorder/Portable/Power (`M12`), Wave 2 Originals (`M13`).
- `crates/kodai-engine/assets/engines.json` checksums remain `pending-release-pin` until pinned against official `ggml-org/llama.cpp` release artifacts; use a system `llama-server` on `PATH` or `KODAI_ENGINE_MANIFEST` in the meantime.
- Hardware/live-provider items awaiting manual sign-off are listed in [`docs/MANUAL_TESTS.md`](docs/MANUAL_TESTS.md).

## Quickstart
```bash
git clone https://github.com/utkarsh-manoj-pandey/kodai.git && cd kodai
cargo build --release -p kodai-cli
./target/release/kodai --version
./target/release/kodai doctor --gpu
./target/release/kodai config validate
./target/release/kodai index
./target/release/kodai map --budget 400
./target/release/kodai eval mem --files 20000
```

Run a task against a local OpenAI-compatible server (e.g. Ollama / `llama-server`):
```bash
KODAI_BASE_URL=http://127.0.0.1:11434/v1 KODAI_MODEL=qwen2.5-coder:7b \
  ./target/release/kodai run "Explain src/main.rs" --mode plan
```

## Measured baseline (Linux x86_64 release build)
- **Stripped binary:** ~11.8 MiB (target < 25 MB)
- **Cold start (`--version`):** ~3.3 ms (target < 150 ms)
- **Idle / Peak RSS (20k-file index + mock loop):** ~6.65 MiB / ~26.02 MiB (targets < 40 MB / < 120 MB)
- Details and un-cherry-picked mock harness logs: [`docs/benchmarks/baseline.md`](docs/benchmarks/baseline.md).

## Development & quality gate
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python3 scripts/update_checker.py
```

## Documentation map
- Spec entry point: [`instructions/README/00_START_HERE.md`](instructions/README/00_START_HERE.md)
- Living progress tracker: [`instructions/README/PROGRESS.md`](instructions/README/PROGRESS.md)
- Architecture Decision Records: [`instructions/README/DECISIONS.md`](instructions/README/DECISIONS.md)
- Automated compliance report: [`CHECKER.md`](CHECKER.md)
- Architecture overview: [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)
- Sandbox matrix: [`docs/sandbox-matrix.md`](docs/sandbox-matrix.md)
- Unsafe code registry: [`docs/UNSAFE_REGISTRY.md`](docs/UNSAFE_REGISTRY.md)
- Manual hardware/live tests: [`docs/MANUAL_TESTS.md`](docs/MANUAL_TESTS.md)

## License
MIT — see [`LICENSE`](LICENSE). Third-party components (llama.cpp, tree-sitter grammars, model weights, doc packs) carry their own licenses.
