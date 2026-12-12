# Manual Hardware & Live-Provider Tests

Items that require local GPUs, live LLM servers, or external cloud accounts are recorded here when automated CI cannot cover them.

## M01-LIVE-01: Local OpenAI-compatible server (Ollama / LM Studio / llama.cpp)
- **Prerequisite:** Local server running on `http://127.0.0.1:11434/v1` with a coding model (e.g. `qwen2.5-coder:7b`).
- **Steps:**
  1. `kodai doctor --providers` → verify `providers` reports `[OK]`.
  2. In a fixture git repo, run `KODAI_MODEL=qwen2.5-coder:7b kodai run "Rename foo to bar across src/ and update tests"`.
  3. Approve edits at `[y]es / [n]o` prompt.
  4. Verify tests pass, then run `kodai undo` and verify `git status` is clean.
- **Status:** `NEEDS HUMAN TEST`

## M01-LIVE-02: Cloud OpenAI-compatible API
- **Prerequisite:** `KODAI_BASE_URL` and `KODAI_API_KEY` set for a cloud endpoint.
- **Steps:**
  1. `kodai doctor --providers` → verify `[OK]`.
  2. Run `kodai run "Summarize README.md" --mode plan`.
- **Status:** `NEEDS HUMAN TEST`

## M02-WIN-01: Windows Job Object, Junctions, ADS, and 8.3 Short Names
- **Prerequisite:** Windows 10/11 host with Rust toolchain.
- **Steps:**
  1. Run `cargo test --workspace` on Windows.
  2. Create an NTFS directory junction pointing outside the workspace (`mklink /J escape C:\Windows\System32`) and verify `kodai_safety::paths::resolve` returns `OutsideWorkspace`.
  3. Verify `kodai-sandbox` Job Object terminates a spawned `cmd /c ping -n 30 127.0.0.1` tree.
- **Status:** `NEEDS HUMAN TEST`

## M02-FUZZ-01: 60-second `cargo-fuzz` Run on `cmdparse_fuzz` and `paths_fuzz`
- **Prerequisite:** Nightly Rust + `cargo-fuzz` installed (`cargo install cargo-fuzz`).
- **Steps:**
  1. `cargo fuzz run cmdparse_fuzz -- -max_total_time=60`
  2. `cargo fuzz run paths_fuzz -- -max_total_time=60`
- **Status:** `NEEDS HUMAN TEST`

## M03-ENGINE-01: Real 3B–7B GGUF Pull + Offline `kodai run --provider local` (Linux/macOS/Windows)
- **Prerequisite:** Real `llama-server` binary (system PATH or installed via verified manifest) and network access for initial model pull.
- **Steps:**
  1. `kodai models pull Qwen/Qwen2.5-Coder-3B-Instruct-GGUF:Q4_K_M` (confirm size prompt).
  2. `kodai models info qwen2.5-coder-3b-instruct-q4_k_m` and `kodai models recommend qwen2.5-coder-3b-instruct-q4_k_m`.
  3. Disable network / go offline, then run `kodai run "Explain src/main.rs" --provider local --mode plan` on Linux, macOS, and Windows.
- **Status:** `NEEDS HUMAN TEST`

## M03-GPU-01: Vulkan / Metal Acceleration & `kodai tune`
- **Prerequisite:** Host with Vulkan-capable GPU (AMD/Intel/NVIDIA on Linux/Windows) or Apple Silicon macOS (Metal), and `llama-server` built with Vulkan/Metal.
- **Steps:**
  1. `kodai doctor --gpu` → verify non-software GPU device is listed and `recommended_backend` is `vulkan` (or `metal`).
  2. `kodai tune --model <id>` → verify `pp tok/s`, `tg tok/s`, and `backend_profile.json` written.
  3. Record hardware, OS, backend, model, `pp tok/s`, `tg tok/s` in `instructions/README/docs/GPU_BACKEND_MATRIX.md` and `instructions/README/PROGRESS.md`.
- **Status:** `NEEDS HUMAN TEST`

## M03-ORPHAN-01: Managed Sidecar Termination on Exit / Interrupt (Windows/macOS/Linux)
- **Prerequisite:** Running `kodai run ... --provider local` on each Tier-1 OS.
- **Steps:**
  1. Start `kodai run "List files" --provider local` and interrupt with `Ctrl+C` (or wait for normal exit).
  2. Verify via `ps` / `pgrep llama-server` (Unix) or Task Manager / `Get-Process llama-server` (Windows) that zero orphan `llama-server` processes remain.
- **Status:** `NEEDS HUMAN TEST`

## M03-MANIFEST-01: Pin Real `engines.json` Checksums & Test `kodai engine install`
- **Prerequisite:** Network access and official `ggml-org/llama.cpp` release checksums for the pinned build tag.
- **Steps:**
  1. Populate real SHA-256 digests and asset sizes in `crates/kodai-engine/assets/engines.json`.
  2. Run `kodai engine install cpu` (and `vulkan` / `metal`) on Linux, macOS, and Windows and verify `kodai doctor --gpu`.
- **Status:** `NEEDS HUMAN TEST`
