# Kodai

> **A low-RAM, model-agnostic, cross-platform autonomous coding agent.**
> Runs on modest hardware. Talks to any local or cloud model. Uses any GPU.

![License: MIT](https://img.shields.io/badge/license-MIT-green)
![Status: alpha (M00–M05 implemented)](https://img.shields.io/badge/status-alpha%20(M00--M05)-blue)
![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux-blue)

**Status:** Specification bundle accompanying the active Rust workspace (`v0.1.0`, **M00–M05** implemented; **M06 OS Sandbox** is next). See the root [`../README.md`](../README.md) for current build/usage details and [`README/PROGRESS.md`](README/PROGRESS.md) for live milestone tracking. The complete design and build plan live in [`README/`](README/).

## The motto
1. **LOW RAM** — the agent itself is tiny; memory is budgeted and enforced.
2. **CROSS-PLATFORM** — Windows, macOS, Linux (x86_64 + ARM64).
3. **ANY GPU** — NVIDIA, AMD, Intel, Apple, or anything with a working Vulkan driver; CPU always works.

## What Kodai aims to be
- Works with **local** GGUF models (managed llama.cpp sidecar) **and** external APIs (OpenAI-compatible, Anthropic, Gemini).
- Makes small models useful through scaffolding: grammar-constrained tool calls, structural edits, tiered verification, escalation.
- Safe by construction: sandboxing per OS, permission engine, secret tokenization, egress ledger, audit log, no telemetry.
- Built-in differentiators ("Originals"): RAM Governor, Model Exam, Scaffold Dial, Structural Edit Compiler, Shadow Workspace, Run Contract, GPU failover, Resource Arbiter, Trust Ladder, and more. See [`README/03_kodai_originals_K1-K20.md`](README/03_kodai_originals_K1-K20.md) and [`README/03b_originals_wave2_K21-K26.md`](README/03b_originals_wave2_K21-K26.md).

## Building it (with an AI coding assistant)
Open this repo in your AI IDE and say:

> **Refer to the README folder and build Kodai.**

The assistant starts at [`README/00_START_HERE.md`](README/00_START_HERE.md) and works milestone by milestone, tracking status in [`README/PROGRESS.md`](README/PROGRESS.md).

## Documentation map
See [`README/00_START_HERE.md`](README/00_START_HERE.md) §2 for the full index.

## License
MIT — see [LICENSE](LICENSE). Third-party components (llama.cpp, tree-sitter grammars, model weights, doc packs) have their own licenses.
