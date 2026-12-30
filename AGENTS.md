# AGENTS.md

You are working on **Kodai**, an open-source (MIT) low-RAM, cross-platform, model-agnostic autonomous coding agent (Rust core).

**Before doing anything, read `instructions/README/00_START_HERE.md` and follow it.** It defines the build protocol, the milestone order, the safety rules, and how to track progress (`instructions/README/PROGRESS.md`, `instructions/README/DECISIONS.md`).

Non-negotiables (details in `instructions/README/`):
1. LOW RAM  2. CROSS-PLATFORM (Windows/macOS/Linux)  3. ANY GPU for local inference (CPU always works)
4. Safety enforced in code/OS, never only in prompts  5. No telemetry  6. Never invent crates/APIs/flags: verify.
