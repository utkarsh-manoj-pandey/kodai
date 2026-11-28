# M10 — GPU Mesh (all backends, tune, hot failover) + Model Exam + adaptive Scaffold Dial

**Goal:** deliver the **ANY GPU** promise robustly: NVIDIA/AMD/Intel/Apple/other all supported through the best-available backend, with automatic selection and crash-proof failover; plus measured model capability (Model Exam) driving adaptive scaffolding.

**Read first:** `06_local_inference_universal_gpu.md`, `docs/GPU_BACKEND_MATRIX.md`, `03c` (K2, K3, K10), `docs/EVALS_SPEC.md` (Model Exam).

## Deliverables
1. **Backends:** integrate **CUDA**, **ROCm/HIP**, **SYCL** engine builds (via prebuilt assets/manifest; dynamic-backend-loading where the pinned engine supports it) alongside CPU/Vulkan/Metal. Manifest entries per `(os, arch, backend)`; installer picks only what applies. Capability checks per backend (driver/runtime presence) *before* attempting launch.
2. **`kodai tune` (full):** per `03c` K10: enumerate → microbenchmark → ngl binary search with VRAM safety margin → rank → store `BackendProfile` with **driver fingerprint**; auto re-tune on fingerprint change; `--quick`/`--full`; machine-readable output.
3. **Hot failover supervisor:** watchdog (heartbeat + token progress), failure classification (`Crashed|Oom|Hung|Stalled`), fallback along ranked list with parameter reduction on OOM, in-flight request replay, quarantine after repeated failure, user notification. **Fault-injection tests** with fake engine.
4. **GPU Doctor v2:** failure-signature → fix-message table (vendor + OS specific), `kodai doctor --gpu --explain`.
5. **Partial offload + hybrid:** auto `ngl` tuning, optional multi-device split flags if pinned engine supports; CPU+iGPU+dGPU handling.
6. **Model Exam (K2):** exam runner using production loop; tasks per `docs/EVALS_SPEC.md`; `CapabilityProfile` output; caching; `kodai models exam <model> [--quick|--full]`; profile consumed by router + dial.
7. **Adaptive Scaffold Dial (K3 full):** runtime up/down rules with rate limiting and logging.
8. **External-server escape hatch hardening:** treat Ollama/LM Studio/llama.cpp server as `openai-compatible` provider with a *probe* to learn capabilities (context length, tool support) and optional exam.
9. **Hardware matrix doc:** `docs/gpu-matrix.md` updated with tested configurations (honest: tested / reported-working / untested).

## Tests
- Fake engine fault injection: crash during prefill, mid-generation, hang, OOM message, slow-start; verify session continues on next backend; quarantine logic.
- Ranking/tuning logic unit tests with synthetic benchmark results.
- Fingerprint change detection tests.
- Exam determinism tests with mock models ("perfect", "sloppy", "broken"); monotonic scoring.
- **Manual GPU lab** (record in `docs/MANUAL_TESTS.md`): NVIDIA (Windows+Linux), AMD (Linux ROCm/Vulkan, Windows Vulkan), Intel (Arc/iGPU: Vulkan and SYCL), Apple Silicon (Metal), plus a CPU-only old machine. Record tok/s, VRAM, backend chosen, failures.

## Definition of Done
- [ ] On the lab machines, `kodai tune` selects a working accelerated backend, or clearly reports why not and falls back to CPU.
- [ ] Killing the engine mid-generation never kills the session (automated test).
- [ ] Model Exam produces reproducible profiles and the router/dial use them.
- [ ] `PROGRESS.md` updated with matrix of verified hardware.

## Pitfalls
- Driver/runtime mismatches (CUDA toolkit vs driver; ROCm unsupported GPUs; Vulkan ICD missing) produce confusing errors — map them in GPU Doctor.
- Benchmarks must use warmed-up runs; discard first-run shader compile/caching effects (Vulkan especially).
- VRAM "free" numbers lie on shared-memory iGPUs; use conservative margins.
- Don't assume the engine's flag names; use the `EngineFlags` adapter + `--help` verification.

## Out of scope
LAN Mesh and Draft Pairing (M13).
