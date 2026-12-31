# Kodai Benchmarks — M04 & M05 Baseline

> Honest measurements captured locally; never cherry-picked or guessed. Note unit distinction: spec targets use decimal `MB`, while `sysinfo` and `ru_maxrss` report binary `MiB` (1 MiB = 1.048576 MB).

## Environment (M04 / M05)
- **M04 Date / Commit:** 2026-12-22 / `f6c59a4` (+ M04 working tree changes)
- **M05 Date / Commit:** 2026-12-22 / `f6c59a4` (+ M05 working tree changes)
- **OS / Arch:** Linux x86_64
- **Rust:** `rustc 1.98.1` (`cargo 1.98.1`)
- **Profile:** `release` (`opt-level = "s"`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`)
- **Grammars compiled:** `lang-rust`, `lang-python`, `lang-js`, `lang-ts`, `lang-go`

## Resource & Size Measurements (Real)
| Metric | Measured | Target (§12.1) | Method / Notes |
|---|---|---|---|
| Stripped binary size (`target/release/kodai`) | **11.77 MiB** (12,346,504 B, M04) / **11.82 MiB** (M05) | < 25 MB | Bundled SQLite FTS5 + 5 tree-sitter grammars + `notify` + `blake3` (up from 6.3 MiB in M03) |
| Cold start (`kodai --version`) | **3.3 ms** (M04) | < 150 ms | Median single run via `time.perf_counter()` |
| Idle RSS (`kodai --version`) | **13.30 MiB** (13,624 KiB, M04) | < 40 MB | `resource.getrusage(RUSAGE_CHILDREN).ru_maxrss` (process peak incl. loader/shutdown) |
| Idle RSS (`kodai eval mem` startup) | **6.65 MiB** (M05) | < 40 MB | `sysinfo::Process::memory()` sampled in-process before indexing ([mem-m05.json](mem-m05.json)) |
| Active peak RSS (KodaiBench-mini `mock`) | **8 MiB** (M04) | < 120 MB | Sampled via `sysinfo` inside `kodai eval run` |
| Active peak RSS (20k-file index + mock loop) | **26.02 MiB** (M05) | < 120 MB | 100 ms `sysinfo` sampler thread inside `kodai eval mem` ([mem-m05.json](mem-m05.json)) |
| Self-index (Kodai repo: 246 files, 1,323 symbols, 556 imports) | `db_bytes = 2,203,648` (2.10 MiB) | < 150 MB (100k files) | `.kodai/index.db` WAL + FTS5 |
| Incremental no-op re-index (246 files) | **80.8 ms** | < 1 s (single file) | Fast size+mtime+BLAKE3 skip path |
| 20k-file synthetic index (M05) | **2,539 ms** | — | Cached tree-sitter queries, 256-file batch transactions, stem-indexed import resolution |
| `kodai map --budget 400` determinism | Byte-identical (`1,350` bytes) | Required (K9) | Verified across repeated runs |

## M05 Memory Regression Gate
- **Raw artifact:** [mem-m05.json](mem-m05.json)
- **Result:** `passed: true` (`files = 20000`, `idle_rss_mb = 6.65`, `peak_rss_mb = 26.02`, `binary_mb = 11.82`). Note: sampled inside the same process rather than a separate harness process.

## KodaiBench-mini v0 — Deterministic Mock Harness Baseline
- **Command:** `./target/release/kodai eval run --suite mini --model mock --out-dir docs/benchmarks/mock-m04`
- **Raw artifacts:** [results.json](mock-m04/results.json), [results.md](mock-m04/results.md)
- **Result:** `0/10` pass (expected — mock harness only calls `list_dir` then `finish` to prove fixture integrity, check-script failures, and zero crashes/hangs). `Agent OK: 10/10`, wall time `10,746 ms`, peak RSS `8 MiB`.

## Real 7B Model & K9 Prefill Baselines
- **Status:** `NEEDS HUMAN TEST` (`M04-EVAL-01`, `M04-SCALE-01`, `M05-KV-01` in [MANUAL_TESTS.md](../MANUAL_TESTS.md)).
- Real 7B local model inference (`kodai eval run --suite mini --model local`), 50k-file synthetic index benchmark, and 6k-token KV prefill speedup require target hardware and model weights.
