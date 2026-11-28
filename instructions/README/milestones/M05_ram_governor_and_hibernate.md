# M05 — RAM Governor, Hibernate (KV snapshots, idle unload), memory CI

**Goal:** make "LOW RAM" **enforced and measured**. Add the Governor (K1), Hibernate (K9), and CI checks that fail the build on memory/binary-size regressions.

**Read first:** `12_low_ram_budget.md`, `03c` (K1, K9), `06_local_inference_universal_gpu.md` §6.5.

## Deliverables
1. **`MemorySource` trait + real impl** (`sysinfo` for system; per-process RSS for agent and engine PID; handle platform differences — on failure degrade to system-available-only and report via doctor).
2. **Governor state machine** (`kodai-governor`) exactly per `03c` K1: thresholds, hysteresis, adaptive sampling, action emission. Pure logic, no I/O (testable).
3. **Action executors** wired into the system:
   - `ShrinkRetrieval`/`DropToolCache`/`CompactEarly`/`LowerBatch` → context manager + engine params.
   - `QuantizeKv`/`ReduceCtxNextLoad` → **engine relaunch plan** (state: save snapshot → stop → relaunch with new params → restore if compatible).
   - `PauseIndexing` → index scheduler.
   - `Hibernate` → unload; `CloudFallback` only if policy allows and user opted in; `CheckpointAndPause` → clear message + resume instructions.
4. **KV snapshots** (K9): `KvSnapshot` trait; llama.cpp slot save/restore implementation (verify flags/endpoints on pinned engine; engines without support return `Ok(false)`); snapshot key; disk cache with size cap + LRU.
5. **PromptBuilder prefix discipline:** split `stable_prefix` / `volatile_tail`; add a **test** asserting the prefix is byte-identical across turns and sessions (excluding intended changes).
6. **Idle unload** with `idle_unload_minutes`; transparent reload with "waking model…" UI state.
7. **Budget auto-computation** (`budget.ram_mb = "auto"`) and display in `doctor`.
8. **Memory regression CI**
   - `evals/mem/scenario.rs` (or script): start Kodai headless with the **mock provider**, index a fixture repo (generated, ~20k small files), run a scripted task, sample RSS every 100 ms (cross-platform: `sysinfo` in a harness process), output JSON `{idle_rss, peak_rss}`.
   - CI fails if idle > target×1.10 or active > target×1.10 (targets in `12_low_ram_budget.md`). Store history as artifact.
   - Binary-size check: fail if release binary > threshold.
9. **Dependency budget report:** `cargo bloat`/`cargo tree` summary in CI artifact for review.

## Tests
- Governor: table-driven transitions with fake source; hysteresis; no actions when Green; Red → Hibernate → recovery → restore sequence.
- Fake engine with snapshot support: save/restore/invalidation/LRU eviction.
- Prompt prefix stability test.
- Integration with real engine (manual): measure prefill time with and without snapshot on a 6k-token prefix; record in `docs/MANUAL_TESTS.md`.
- Synthetic pressure test: run under a cgroup/ulimit-style limit (Linux CI) or simulated `MemorySource` (all OSes).

## Definition of Done
- [ ] Idle RSS < 40 MB and active < 120 MB **or** documented, justified deviation with a plan to fix.
- [ ] Hibernate/restore works end-to-end with the real engine on at least Linux and one other OS (or "NEEDS HUMAN TEST" with procedure).
- [ ] Memory/binary-size CI gates active and green.
- [ ] `PROGRESS.md` updated with measured numbers.

## Pitfalls
- RSS on macOS/Windows includes shared pages; document measurement semantics; prefer "private working set"-like metrics where available.
- Relaunching the engine mid-request: ensure in-flight requests are cancelled or replayed (design with M10 failover in mind).
- Don't let the governor itself allocate unboundedly (ring buffer for samples).

## Out of scope
Resource Arbiter (M13), power/thermal (M12).
