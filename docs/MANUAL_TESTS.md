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
