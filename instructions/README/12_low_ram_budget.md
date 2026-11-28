# 12. The low-RAM budget

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

### 12.1 Targets (to be validated in CI; adjust honestly)

| Metric | Target |
|---|---|
| Agent idle RSS (no model, no LSP) | **< 40 MB** |
| Agent active RSS (excluding model/engine/LSP) | **< 120 MB** |
| Cold start to prompt | **< 150 ms** (no model load) |
| Binary size (without engine) | **< 25 MB** stripped |
| Index memory for a 100k-file repo | **< 150 MB** (mmap'd; lazy) |
| Model idle-unload to ~0 RAM | yes (K9) |
| Subagents | capped (default max 1 to 2) |

### 12.2 Techniques

- Rust, no GC, no Electron, no embedded Python in the core.
- `opt-level = "z"` or `"s"` where it pays off; `lto = "fat"`, `codegen-units = 1`, `panic = "abort"` (consider), `strip = true`.
- Tokio with a **small worker pool**; avoid thread-per-task; bounded channels everywhere.
- Streaming everywhere; no whole-repo loads; no unbounded `Vec<u8>` of tool output.
- Lazy-load tree-sitter grammars (feature-gate languages; load on demand).
- Language servers started lazily, killed when idle.
- SQLite with mmap and small page cache; vector search optional.
- Quantized GGUF models, mmap model loading, KV-cache quantization, tunable context/batch.
- The RAM Governor (K1) as the adaptive backstop.
- **Dependency budget:** every new crate must justify binary-size and RAM cost in the PR description.

### 12.3 Enforcement in CI

- A **memory regression test** runs a scripted scenario (open repo, index, run a mock-provider task) while sampling RSS, and **fails the build** if the target is exceeded by more than 10%.
- Binary-size check with a threshold.
- Track results over time (store as CI artifacts or a simple JSON history).
