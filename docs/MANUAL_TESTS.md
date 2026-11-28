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
