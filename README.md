# Kodai

> **A low-RAM, model-agnostic, cross-platform autonomous coding agent written in Rust.**
> Runs on modest hardware. Talks to any local or cloud model. Uses any GPU.

![License: MIT](https://img.shields.io/badge/license-MIT-green)
![Status: alpha (M00–M05 implemented)](https://img.shields.io/badge/status-alpha%20(M00--M05)-blue)
![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux-blue)

**Status:** Active development (`v0.1.0`, **M00–M05** implemented with hardware/live-provider gaps tracked in [`docs/MANUAL_TESTS.md`](docs/MANUAL_TESTS.md); **M06 OS Sandbox** is next). The full specification lives in [`instructions/README/`](instructions/README/00_START_HERE.md).

**Toolchain:** Rust `1.91+` (`rust-version = "1.91"` in [`Cargo.toml`](Cargo.toml); `rust-toolchain.toml` tracks `stable` with `rustfmt` and `clippy`).

## The motto
1. **LOW RAM** — the agent itself stays tiny (targets: idle < 40 MB, active < 120 MB, binary < 25 MB stripped).
2. **CROSS-PLATFORM** — Windows, macOS, Linux (x86_64 + ARM64).
3. **ANY GPU** — NVIDIA, AMD, Intel, Apple, or anything with a working Vulkan driver; CPU always works.

Non-negotiables: safety enforced in code/OS (not only in prompts), **no telemetry**, **MIT license**.

## What is built today (M00–M05)
- **Core CLI & agent loop** (`kodai-cli`, `kodai-core`, `kodai-providers`): streaming OpenAI-compatible + managed local `llama-server` providers (redirects disabled, HTTPS enforced for remote Bearer keys, redacted `Debug` & capped error bodies, bounded `SseParser` `data:` lines, EOF truncation detection), retry/backoff/HTTP-date `Retry-After`, UTF-8-safe SSE decoding, `PromptBuilder` K9 prefix discipline (`KODAI.md` / `AGENTS.md` loaded safely via `Workspace` + `open_verified_read` + taint marking), K3 `ScaffoldPolicy` v1 (`parallel_tools` respected), deterministic compaction, full `Config.budget` enforcement, deep-merged safety-floor config loading (project config cannot wipe or hijack global providers/commands), redacted atomic `SessionStore`, `--mode plan|ask|auto`, and `KillSwitch` (two-press `Ctrl+C` / `SIGTERM` / authenticated `kodai stop`).
- **Safety core v1** (`kodai-safety`, `kodai-sandbox`, `kodai-ledger`): `kodai_safety::resolve` path confinement & `rules/protected_paths.toml` (incl. `.env*`, `.git`, `.kodai`, `kodai.toml`, `id_*`, shell rc files, credential stores), dangling-symlink rejection, `O_NOFOLLOW`/`O_NONBLOCK` opens, unified FIFO read-before-write fingerprint tracking, parent-symlink-verified atomic writes, TOML permission engine (`Plan` mode protects sensitive non-mutating actions, normalized `argv0`/`path_glob`, hardened `.kodai/approvals.toml`), structural bash/PowerShell/cmd parser (inline `env` checks, recursive shell `-c`/construct merging, wrapper unwrapping, fork-bomb detection, `--flag=value` & read-secret checks), `Cow`-based secret redaction, Unix `killpg` (+ Linux `PR_SET_PDEATHSIG` `getppid` guard) / Windows RAII Job Object kill trees, and SHA-256 hash-chained append-only audit log (monotonic rotation indexing, atomic anchor, bounded streaming verify, fail-loud startup).
- **Managed local inference** (`kodai-engine`, `kodai-models`): `llama-server` sidecar supervisor using private `0o600` `--api-key-file` + `LaunchGuard` cleanup + `Hung`/`Crashed`/`Oom` monitoring, manifest validation & Central-Directory/extended-header-safe archive inspection, bounded concurrent pipe-draining hardware/help probes + `rules/gpu_doctor.toml` (`kodai doctor --gpu`), GGUF v1–v3 metadata parser (`MAX_ARRAY_LEN = 1_048_576`, 64 MiB header cap for modern 102k–256k-vocab coding models), topology-aware memory recommender (no discrete-GPU misclassification), SQLite model registry (`kodai.db`, `schema_version` + `mmap_size`), HTTPS/redirect-safe resumable model puller with pre-rename SHA-256 & GGUF verification, and `kodai tune`.
- **Small-model quality** (`kodai-index`, `kodai-edit`, `kodai-context`, `kodai-verify`, `kodai-tools`): SQLite WAL/mmap/FTS5 symbol index (`rowid`-keyed FTS5, `RETURNING id`, `journal_size_limit`, symlink/`ProtectedPaths`/`.gitignore` checks in watcher & single-file indexing, batched import resolution, 5 feature-gated tree-sitter grammars), K4 Structural Edit Compiler (scoped AST rename with shorthand expansion, 1,024-error multiset syntax checks, strict `oneOf` JSON schema, bounded reads), deterministic `RepoMap` (focus-file preservation, dangling PageRank redistribution), K17 tiered verifier (`rules/toolchains.toml`, `--` separators, head+tail output capture, env scrubbing, multi-file toolchains, Go `(?i)` filter), bounded `kodai-tools` (`EditTool` overflow guard, `VerifyTool` path/flag validation, `SearchSymbolsTool` protection filter), and KodaiBench-mini v0 (`evals/kodaibench-mini/`).
- **RAM Governor & KV Cache Foundation** (`kodai-governor`, `kodai-engine::kv_cache`): K1 pressure state machine with hysteresis, `GovAction::Wake`, explicit opt-in `routing.allow_cloud_fallback` (default `false`), bounded 60-sample history, K9 disk-capped LRU `KvCacheStore` (startup `enforce_budget()` wired, fail-closed index loading) + `LlamaSlotKvSnapshot` client + `IdleUnloader`, and continuous 100 ms RSS regression gate (`kodai eval mem`).
- **Checkpoints & undo** (`kodai-shadow`): git-CLI checkpoints (excluding `.kodai/` and preserving `.env`, `node_modules/`, `.venv/`, and all gitignored files on `kodai undo`) plus bounded non-git fallback snapshots (recording `skipped` large files so they are never deleted on undo, verifying blob SHA-256 and safe paths before touching user files).

## Current gaps & upcoming milestones
- **K1 / K9 completion:** `AgentLoop` handles governor `PauseIndexing`, `CompactEarly`, `ShrinkRetrieval`, `Wake`, and safe `CheckpointAndPause` under `Red` pressure; automatic engine relaunch executor, adaptive background sampling, automatic per-turn KV snapshot save/restore, and idle-unload daemon loops remain pending.
- **M06 (next):** OS-level sandbox (`Landlock`/`seccomp`/`bubblewrap`, macOS Seatbelt, Windows restricted token/AppContainer + `CREATE_SUSPENDED` Job Object assignment, container mode, local allow-list egress proxy) + sandboxed `shell`/`run_tests`/`build` tools.
- **M07–M13:** `ratatui` TUI, Blast-Radius Preview & Token X-ray (`M07`), Shadow Workspace & Run Contract (`M08`), native Anthropic/Gemini providers, OS keychain (`keychain:`), `preview_before_send`, Egress Ledger & Escalation Briefs (`M09`), CUDA/HIP/SYCL & Model Exam (`M10`), MCP/LSP/plugins (`M11`), Flight Recorder/`kodai session export --redact`/Portable/Power (`M12`), Wave 2 Originals (`M13`).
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
- **Stripped binary:** 11.77 MiB (M04) / 11.82 MiB (M05) — target < 25 MB (25,000,000 bytes)
- **Cold start (`--version`):** ~3.3 ms — target < 150 ms
- **Idle RSS:** 13.30 MiB (`ru_maxrss`, `kodai --version`) / 6.65 MiB (`sysinfo` inside `kodai eval mem`) — target < 40 MB
- **Peak active RSS (20k-file index + mock loop):** 26.02 MiB (`sysinfo`) — target < 120 MB
- Details and measurement notes: [`docs/benchmarks/baseline.md`](docs/benchmarks/baseline.md).

## Development & quality gate
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo doc --workspace --no-deps
cargo deny check                 # requires cargo-deny
python3 scripts/update_checker.py # regenerates CHECKER.md; exits 1 on compliance failure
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
