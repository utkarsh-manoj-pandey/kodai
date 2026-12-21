# Kodai Benchmarks — M04 Baseline

> Honest measurements captured locally; never cherry-picked or guessed.

## Environment
- **Date:** 2026-12-22
- **Commit:** `f6c59a4` (+ M04 working tree changes)
- **OS / Arch:** Linux x86_64
- **Rust:** `rustc 1.98.1` (`cargo 1.98.1`)
- **Profile:** `release` (`opt-level = "s"`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`)
- **Grammars compiled:** `lang-rust`, `lang-python`, `lang-js`, `lang-ts`, `lang-go`

## Resource & Size Measurements (Real)
| Metric | Measured | Target (§12.1) | Notes |
|---|---|---|---|
| Stripped binary size (`target/release/kodai`) | **12,346,504 bytes (11.77 MiB)** | < 25 MB | Includes bundled SQLite FTS5 + all 5 tree-sitter grammars + `notify` + `blake3` (up from 6.3 MiB in M03) |
| Cold start (`kodai --version`) | **3.3 ms** | < 150 ms | Median single run via `time.perf_counter()` |
| Idle max RSS (`kodai --version`) | **13.30 MiB** (13,624 KiB) | < 40 MB | Via `resource.getrusage(RUSAGE_CHILDREN).ru_maxrss` |
| Active peak RSS (KodaiBench-mini `mock`) | **8 MiB** | < 120 MB | Sampled via `sysinfo` inside `kodai eval run` |
| Self-index (Kodai repo: 246 files, 1,323 symbols, 556 imports) | `db_bytes = 2,203,648` (2.10 MiB) | < 150 MB (100k files) | `.kodai/index.db` WAL + FTS5 |
| Incremental no-op re-index (246 files) | **80.8 ms** | < 1 s (single file) | Fast size+mtime+BLAKE3 skip path |
| `kodai map --budget 400` determinism | Byte-identical (`1,350` bytes) | Required (K9) | Verified across repeated runs |

## KodaiBench-mini v0 — Deterministic Mock Harness Baseline
- **Command:** `./target/release/kodai eval run --suite mini --model mock --out-dir docs/benchmarks/mock-m04`
- **Raw artifacts:** [results.json](mock-m04/results.json), [results.md](mock-m04/results.md)
- **Result:** `0/10` pass (expected — mock harness only calls `list_dir` then `finish` to prove fixture integrity, check-script failures, and zero crashes/hangs). `Agent OK: 10/10`, wall time `10,746 ms`, peak RSS `8 MiB`.

## Real 7B Model Baseline
- **Status:** `NEEDS HUMAN TEST` (`M04-EVAL-01` in [MANUAL_TESTS.md](../MANUAL_TESTS.md)).
- Real 7B local model inference (`kodai eval run --suite mini --model local`) and 50k-file synthetic index benchmark (`M04-SCALE-01`) were not executed in this sandboxed build session; run on target hardware and append results here without overwriting the mock harness section.
