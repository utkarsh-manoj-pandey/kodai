# 22. Repository layout

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

```text
kodai/
├─ Cargo.toml                    # workspace
├─ README.md  LICENSE  CHANGELOG.md  CONTRIBUTING.md  SECURITY.md  CODE_OF_CONDUCT.md
├─ kodai.example.toml
├─ crates/
│  ├─ kodai-cli/                 # binary, arg parsing, command dispatch
│  ├─ kodai-core/                # agent loop, planner, scaffold dial, run contract
│  ├─ kodai-context/             # budgeter, compaction, repo map, X-ray
│  ├─ kodai-providers/           # LlmProvider trait + openai-compat, anthropic, gemini, local
│  ├─ kodai-engine/              # engine supervisor, backends, tune, hot failover, snapshots
│  ├─ kodai-models/              # model registry, pull, exam (K2)
│  ├─ kodai-edit/                # edit compiler (K4), patch apply, tree-sitter glue
│  ├─ kodai-index/               # SQLite index, symbols, FTS, watcher
│  ├─ kodai-tools/               # tool trait + built-in tools
│  ├─ kodai-verify/              # tiered verification, toolchain detection
│  ├─ kodai-safety/              # permissions, command parser, blast radius, redactor, taint
│  ├─ kodai-sandbox/             # Sandbox trait + linux/macos/windows/container impls
│  ├─ kodai-governor/            # RAM governor, power/thermal policy
│  ├─ kodai-shadow/              # shadow workspace + checkpoints
│  ├─ kodai-ledger/              # egress ledger, audit log, flight recorder
│  ├─ kodai-mcp/                 # MCP client
│  ├─ kodai-plugins/             # python/wasm plugin hosts, hooks, skills
│  ├─ kodai-tui/                 # ratatui UI
│  └─ kodai-testutil/            # mock provider, fixtures, fake memory source
├─ python/
│  ├─ kodai_sdk/                 # plugin SDK (optional)
│  └─ kodai_eval/                # eval harness (optional)
├─ evals/
│  ├─ exam/                      # Model Exam fixtures (K2)
│  └─ kodaibench-mini/           # quality benchmark tasks
├─ fuzz/                         # cargo-fuzz targets
├─ docs/                         # architecture, sandbox-matrix, gpu-matrix, benchmarks, guides
├─ packaging/                    # homebrew, scoop, winget, aur, deb/rpm, installers
└─ .github/workflows/
```

**Suggested core dependencies (verify before use):** `tokio`, `reqwest` (rustls), `serde`/`serde_json`/`toml`, `clap`, `ratatui` + `crossterm`, `tracing` + `tracing-subscriber`, `thiserror`/`anyhow`, `rusqlite` (bundled, FTS5), `tree-sitter` (+ per-language grammars, feature-gated), `ignore` + `globset` (ripgrep family), `similar` (diffs), `notify`, `sysinfo`, `directories`, `keyring`, `portable-pty`, `zstd`, `sha2`/`blake3`, `regex`/`aho-corasick`, `memmap2`, `landlock`/`seccompiler` (Linux), `windows` crate (Windows APIs), `gix` or `git2`, `lsp-types`, an MCP SDK, `wasmtime` (feature-gated), `proptest`, `insta`.
