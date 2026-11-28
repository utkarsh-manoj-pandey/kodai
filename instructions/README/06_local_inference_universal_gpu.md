# 6. Local inference engine and universal GPU support

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

### 6.1 Strategy: build on llama.cpp, do not write an inference engine

llama.cpp already supports a wide spread of hardware backends. Kodai's job is **managing, selecting, tuning, supervising, and failing over between them**, not reimplementing them.

| Backend | Hardware | Role in Kodai |
|---|---|---|
| **CUDA** | NVIDIA | Preferred native backend on NVIDIA. |
| **ROCm / HIP** | AMD (Linux; Windows support varies) | Preferred native backend on supported AMD. |
| **Vulkan** | NVIDIA, AMD, Intel, many integrated/mobile GPUs | **Universal fallback** and sometimes the fastest. |
| **Metal** | Apple Silicon (and some Intel Macs) | Native on macOS. |
| **SYCL** | Intel Arc / iGPU | Preferred native backend on Intel where it works. |
| **CPU** (AVX2 / AVX-512 / NEON / etc.) | Everything | Always-works final fallback. |
| **Others** (e.g., MUSA, CANN, OpenCL, depending on engine version) | Vendor-specific | Supported opportunistically as the engine adds them. |

> **Honesty:** "any GPU" cannot be literally guaranteed (very old GPUs/drivers lack Vulkan or compute support). The guarantee Kodai makes is: **every machine can run on CPU, and every GPU with a working Vulkan (or other supported) driver can accelerate.** `kodai doctor --gpu` tells users exactly what is and isn't working.

### 6.2 Engine delivery

Two supported delivery methods (implement the first, make the second optional):

1. **Prebuilt engine downloads (`kodai engine install`)**: fetch the right prebuilt llama.cpp release asset for OS/arch/backend from the official project releases, **verify checksum**, unpack to the Kodai data dir. (Check the project's current release asset naming; it changes over time.)
2. **Dynamic backend loading**: llama.cpp supports building backends as loadable modules (`GGML_BACKEND_DL`), so one base engine can discover and load CUDA/Vulkan/etc. backends at runtime. Use this where it simplifies shipping.

Users can also bring their own engine/server (`engine = "external"`, e.g., an existing Ollama or LM Studio), in which case Kodai treats it as an OpenAI-compatible provider and skips engine management. This is the escape hatch for exotic hardware.

### 6.3 Hardware detection

Prefer asking the **engine** what devices it can see (for example, its device-listing command) over writing custom GPU enumeration. Supplement with:

- `sysinfo` for RAM/CPU/cores.
- Optional vendor tools if present (`nvidia-smi`, `rocm-smi`, `sycl-ls`, `vulkaninfo`) for diagnostics only.
- Never require elevated privileges.

Detection output feeds `kodai doctor`, `kodai tune`, and the model recommender.

### 6.4 Auto-tuning (`kodai tune`)

For each viable (backend, device) pair:

1. Load a small reference model (or the user's chosen one).
2. Measure prompt-processing and generation tok/s, load time, and peak memory.
3. Probe max stable GPU layer offload for the available VRAM (binary search with safety margin).
4. Pick the best working configuration; store a ranked **backend preference list** (used for failover, K10).
5. Re-run automatically when GPU driver version or engine version changes.

### 6.5 Memory math (for recommendations and the governor)

**Weights (approximate):** `bytes ≈ params × bits_per_weight / 8`. Q4_K_M is roughly 4.5 to 5 bits per weight, so about 0.55 to 0.65 GB per billion parameters.

**KV cache:** `bytes = 2 × n_layers × n_kv_heads × head_dim × n_ctx × bytes_per_element`. Quantizing the KV cache (f16 to q8 to q4) shrinks this substantially at some quality cost; Kodai exposes it as a governor lever (K1).

Approximate starting recommendations (validate with `kodai tune`):

| System RAM (no/weak GPU) | Starting point | Context | Notes |
|---|---|---|---|
| 4 GB | ~1.5B to 3B, Q4 | 4k | Lean on cloud escalation for hard steps. |
| 8 GB | ~7B, Q4_K_M | 8k (KV q8) | Close other apps; mmap helps. |
| 16 GB | 7B to 14B, Q4/Q5 | 16k to 32k | Comfortable. |
| 32 GB+ | 14B to 32B, Q4 | 32k+ | Or a bigger quant of a smaller model. |

With a GPU, VRAM determines how many layers offload; partial offload still helps on low-VRAM cards.

### 6.6 Model management

- `kodai models pull <repo/model:quant>` from Hugging Face or a configured mirror, with resume, checksum/hash verification, and disk-space preflight.
- Local model registry in SQLite (hash, path, quant, size, exam results, last used).
- Garbage collection (`kodai models gc`) for unused models.
- **Never auto-download large files without confirmation and a size estimate.**
