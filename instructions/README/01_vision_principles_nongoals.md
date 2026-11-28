# 1. Vision, principles, non-goals

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

### 1.1 Vision

Most coding agents assume a large cloud model, a fast connection, and a machine with RAM to spare. Kodai targets the opposite situation as well:

- A student on an 8 GB laptop with an integrated GPU.
- A developer on a plane, in a secure facility, or under a strict privacy policy.
- A team that wants one agent that uses a small local model for cheap steps and a strong cloud model only when needed.

Kodai makes **small and local models genuinely useful** by moving intelligence out of the model and into the **scaffolding**: constrained decoding, structured edits, tight verification loops, and aggressive context budgeting. It makes **large cloud models cheaper and safer** by sending them only the minimum necessary context.

### 1.2 Design principles

| # | Principle | Meaning in practice |
|---|-----------|--------------------|
| P1 | **Budget everything** | RAM, tokens, time, cost, and file changes all have explicit, enforced budgets. |
| P2 | **Scaffolding over model size** | If a 3B model fails, first ask "what could the harness do differently?" |
| P3 | **Verify, don't trust** | Every edit is followed by a cheap automatic check. The model's claims are never evidence. |
| P4 | **Reversible by default** | Every risky batch is checkpointed. `kodai undo` always works. |
| P5 | **Untrusted by default** | Model output, file contents, web pages, and tool results are all untrusted input. |
| P6 | **Honest capability reporting** | If the Windows sandbox is weaker than Linux's, Kodai says so. No silent degradation. |
| P7 | **Zero hidden network** | No telemetry by default. Every outbound byte is explainable (see the Egress Ledger). |
| P8 | **Single binary, zero prerequisites** | No "install Python/Node first." Optional extras stay optional. |
| P9 | **Degrade gracefully** | GPU fails, then CPU. Cloud fails, then local. Model weak, then more hand-holding. |
| P10 | **Boring, auditable core** | Small Rust core, minimal dependencies, readable code. |

### 1.3 Non-goals (initially)

- Not an IDE or code editor. Kodai integrates with editors; it does not replace them.
- Not a model trainer or fine-tuner.
- Not a new inference engine. Kodai builds on proven engines (llama.cpp first).
- Not a hosted service. Everything runs on the user's machine.
- Not "magic autonomy." Kodai is autonomous *within a contract and a sandbox*.
