# M03 — Local inference: managed engine, hardware detection, models

**Goal:** a 3B–7B GGUF model runs **fully offline** through Kodai on Windows, macOS, and Linux using a Kodai-managed llama.cpp sidecar, with CPU + Vulkan (+ Metal on macOS) working, grammar-constrained output, and a model manager. This is where the "ANY GPU" promise starts becoming real.

**Read first:** `06_local_inference_universal_gpu.md`, `docs/GPU_BACKEND_MATRIX.md`, `03c` (K9, K10 sections), `05_provider_layer.md`.

## Design decisions to record as ADRs
- **Sidecar process** (not embedded) for crash isolation, clean unload, backend swapping (already ADR-002 in `DECISIONS.md`).
- **Pin an engine version** per Kodai release. Maintain an `EngineFlags` adapter that translates Kodai's `EngineParams` into CLI flags **for that pinned version** and a test that runs `<engine> --help` (in `doctor`) to detect flag drift. **Never hard-code flags from memory; verify against the pinned binary's help output.**
- Engine distribution via **prebuilt release assets** with SHA-256 verification (manifest embedded in Kodai: `engines.json` mapping `(engine_version, os, arch, backend) → (url, sha256, size, binaries)`), not compiled on the user's machine.

## Deliverables
1. **Engine manager (`kodai-engine`)**
   - Data dir layout: `engines/<version>/<backend>/<files>`; `models/`; `cache/kv/`.
   - `kodai engine list|install <backend>|remove|use|bench`. Install: download (resume support), verify checksum, unpack (guard against path traversal in archives — *zip-slip*), mark executable (Unix), record in registry.
   - `EngineBackend` trait + implementations for **cpu**, **vulkan**, **metal**; stubs for **cuda**, **hip**, **sycl** that return "not yet supported in this build" capability (they arrive in M10) but the install manifest may already list them.
2. **Supervisor**
   - Launch sidecar on `127.0.0.1` with a **random free port** and a **random per-launch API key** (`--api-key` equivalent in the pinned engine) so other local processes can't hijack it.
   - Health check loop (`/health`), startup timeout with log capture, clean shutdown (graceful then kill tree), stderr/stdout captured into Kodai logs (size-capped), RSS measurement of the child (feeds K1 later).
   - Crash detection event stream (`EngineEvent`).
3. **Hardware detection**
   - Primary: ask the engine for its device list (`--list-devices` or equivalent in pinned version; verify). Parse into `DeviceInfo{backend, name, vram_total, vram_free?, driver?}`.
   - `sysinfo` for RAM/CPU. Optional probes if tools exist: `nvidia-smi`, `rocm-smi`, `vulkaninfo --summary`, `sycl-ls` — *diagnostic only*, failures are fine.
   - `kodai doctor --gpu`: print devices, installed backends, recommended backend, and **fix hints** from `docs/GPU_BACKEND_MATRIX.md`.
4. **Local provider (`LocalEngineProvider`)**
   - Implements `LlmProvider` via the sidecar's OpenAI-compatible chat endpoint (and native completion endpoint for grammar if needed). Support: streaming, `json_schema`/`grammar` constraints, `cache_prompt`/prefix reuse, `seed`, `stop`.
   - Applies the model's **chat template** (server-side if supported, else read from GGUF metadata).
5. **Model manager (`kodai-models`)**
   - `kodai models pull <hf_repo>[:quant]|<url>`: Hugging Face resolve URLs with **range resume**, size preflight (disk free), SHA-256 verification (from HF LFS pointer metadata when available, else computed and shown), **explicit confirmation with size** (never auto-download multi-GB silently).
   - `kodai models list|rm|info|gc`. Registry in SQLite (`models` table).
   - GGUF header parser (read metadata only: arch, ctx length, layer count, kv heads, quant type, chat template) using a small, bounded reader.
6. **Recommender (v0):** given RAM/VRAM + model metadata, compute weights + KV memory (§6.5 formulas) and recommend `ctx`, `ngl`, `kv_type`. `kodai models recommend`.
7. **Provider integration:** `providers.local` in config (`type = "local-engine"`, `model = "…"`), selectable like any other provider; agent loop uses grammar-constrained tool calls when the profile says so (use `docs/PROMPT_TEMPLATES.md` schemas).
8. `kodai tune` (basic): run a short benchmark on each *installed* backend/device, pick the fastest working; store `BackendProfile` (full version in M10).

## Tests
- Engine manager: manifest parsing; checksum failure; zip-slip rejection; resume download (local test server).
- Supervisor with a **fake engine binary** (tiny Rust test bin implementing `/health` + a trivial chat endpoint): start/stop, crash detection, port collision, API key enforcement.
- GGUF parser: fixtures of tiny synthetic GGUF headers; truncated/corrupt inputs (fuzz).
- Memory math unit tests with known models.
- Integration (manual, recorded in `docs/MANUAL_TESTS.md`): real 3B–7B Q4 model on each OS, CPU + Vulkan; one NVIDIA, one AMD, one Intel, one Apple machine if available. Record tok/s and RAM.

## Definition of Done
- [ ] `kodai models pull …` → `kodai run "<small task>" --provider local` works offline on all three OSes (CPU).
- [ ] Vulkan accelerates on at least one non-NVIDIA GPU (manual test) — or is marked "NEEDS HUMAN TEST" with the procedure written.
- [ ] Engine killed with the agent (no orphan processes) on all OSes (tested).
- [ ] Binary-size and idle-RSS numbers recorded in `PROGRESS.md`.

## Pitfalls
- Windows antivirus/SmartScreen may flag downloaded binaries; document it; verify signatures/checksums.
- macOS Gatekeeper quarantine attribute on downloaded binaries (`xattr`); handle gracefully (clear quarantine on files we downloaded and verified, document).
- Port exhaustion/collisions; firewall prompts (bind loopback only).
- Large downloads: never hold them in memory; stream to disk.
- Don't trust model metadata blindly (corrupt/malicious GGUF): bound all reads and allocations.

## Out of scope
CUDA/HIP/SYCL integration and failover (M10), KV snapshots (M05), Model Exam (M10).
