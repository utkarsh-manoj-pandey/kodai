# GPU / Backend Matrix and GPU Doctor Messages

> **Verify before relying on this.** Backend support depends on the pinned engine version, drivers, and OS. Treat "Typical" as *what to try first*, not a guarantee. Record real results in `docs/MANUAL_TESTS.md` and update this table with *tested / reported / untested* status.

## 1. Backend preference by hardware

| Hardware | OS | Try first | Then | Always works |
|---|---|---|---|---|
| NVIDIA (GTX 10-series and newer typical) | Windows / Linux | **CUDA** | Vulkan | CPU |
| NVIDIA | macOS | n/a (no modern NVIDIA support) | n/a | CPU |
| AMD (Radeon, supported generations) | Linux | **ROCm/HIP** (if GPU/driver supported) | **Vulkan** (Mesa RADV or AMDVLK/proprietary) | CPU |
| AMD | Windows | **Vulkan** (HIP/ROCm builds exist for some GPUs; check support) | HIP where supported | CPU |
| Intel Arc / Xe / iGPU | Linux | **Vulkan** or **SYCL** (oneAPI runtime) — benchmark both | OpenCL/other if engine supports | CPU |
| Intel Arc / Xe / iGPU | Windows | **Vulkan** or **SYCL** — benchmark both | — | CPU |
| Apple Silicon (M-series) | macOS | **Metal** | CPU (NEON) | CPU |
| Intel/AMD GPUs on Intel Mac | macOS | Metal (varies) | CPU | CPU |
| Qualcomm Adreno / Snapdragon X (Windows on ARM) | Windows ARM | Check current engine support (OpenCL or CPU-optimized paths exist/are evolving) | Vulkan if available | CPU (ARM NEON) |
| Mobile/embedded GPUs, older GPUs, other vendors | any | **Vulkan** (if a working driver exists) | OpenCL (if supported) | CPU |
| Vendor-specific accelerators (e.g., Moore Threads, Ascend NPUs) | varies | Engine-specific backends (MUSA, CANN, …) if the pinned engine supports them | — | CPU |
| Headless / no GPU / VM | any | — | — | **CPU** (AVX2/AVX-512/NEON) |

**Universal promise:** every machine runs on CPU; any GPU with a working Vulkan driver (or another backend the engine supports) can accelerate. **We do not promise literally every GPU ever made.**

## 2. Selection algorithm (summary)
1. Ask the engine for visible devices; intersect with installed backends.
2. `kodai tune` microbenchmarks each viable (backend, device); rank by measured tok/s.
3. Preference list stored with **driver fingerprint**. Failover walks the list; CPU is the last entry.
4. Re-tune on driver/engine/hardware change.

## 3. GPU Doctor: failure signatures → fix messages

> Messages must be **specific, actionable, and OS-aware**. Keep them in a data file (`rules/gpu_doctor.toml`) so they can be updated without recompiling.

| Signature (substring/regex on engine/probe output) | Likely cause | Message to show |
|---|---|---|
| `no Vulkan` / `vkEnumeratePhysicalDevices` returns 0 / `ERROR_INITIALIZATION_FAILED` | Missing/old Vulkan driver or ICD | **Linux:** install your GPU's Vulkan driver (`mesa-vulkan-drivers` for AMD/Intel, NVIDIA proprietary driver for NVIDIA) and `vulkan-tools`; verify with `vulkaninfo --summary`. **Windows:** update the GPU driver from your vendor's site. **macOS:** Vulkan isn't native; Kodai uses Metal. |
| `CUDA driver version is insufficient` / `cudart` not found | Driver too old or CUDA runtime missing | Update the NVIDIA driver; or install the matching CUDA runtime libraries; or use the Vulkan backend (`kodai engine use vulkan`). |
| `out of memory` / `cudaMalloc failed` / `ErrorOutOfDeviceMemory` | Not enough VRAM for model + KV cache | Lower GPU layers (`engine.gpu_layers`), reduce context, use a smaller quant, or quantize the KV cache. Kodai will retry automatically with fewer layers. |
| `HIP error` / `hipErrorNoBinaryForGpu` / `invalid device function` | GPU architecture not supported by this ROCm build | Your AMD GPU may not be supported by ROCm; use the Vulkan backend (`kodai engine use vulkan`). |
| `libamdhip64` / `hipblas` not found | ROCm runtime missing | Install ROCm runtime packages for your distro, or use Vulkan. |
| `sycl` device not found / `level_zero` errors | Intel oneAPI/Level Zero runtime missing | Install Intel GPU compute runtime / oneAPI runtime, or use Vulkan. |
| `DLL not found` (Windows, e.g. `vulkan-1.dll`, `cudart64_*.dll`) | Missing runtime on PATH | Install/update the GPU driver; reinstall engine backend (`kodai engine install <backend>`). |
| `Metal: failed to create device` / `MTLCreateSystemDefaultDevice` null | Running in VM/old macOS | Use CPU backend or run natively on Apple hardware. |
| Engine exits immediately with SIGILL / illegal instruction | CPU backend built for newer instruction set | Install the generic/AVX2 CPU build (`kodai engine install cpu-avx2`). |
| Extremely slow generation after GPU selected | Falling back to software Vulkan (llvmpipe/lavapipe/SwiftShader) | Kodai detected a software renderer. Install a real GPU driver or use the CPU backend (often faster than software Vulkan). |
| Works then crashes after minutes | Thermal/driver reset (TDR on Windows) | Lower GPU layers/batch size; update driver; Kodai will fail over automatically. |

**Software-renderer detection:** treat device names containing `llvmpipe`, `lavapipe`, `SwiftShader`, `Microsoft Basic Render` as *not accelerated*; never rank them above CPU.

## 4. Integrated GPUs (shared memory)
- VRAM numbers may be misleading (shared system RAM). Use conservative offload and let the Governor (K1) watch system memory.
- Often a *partial* offload or CPU-only run is best on low-RAM machines; the tuner decides empirically.

## 5. Matrix of tested hardware (fill in as you test)
| Date | Machine | GPU | OS | Backend | Model/quant | pp tok/s | tg tok/s | Notes | Status |
|---|---|---|---|---|---|---|---|---|---|
| | | | | | | | | | untested |
