# 24–25. FAQ and Glossary

**Why Rust, and why not embed Python in the core?**
Rust gives a single small binary, predictable memory use, and safe concurrency. Embedding Python adds tens of MB, packaging pain (especially on Windows), and a prerequisite. Python stays optional for plugins, evals, and experiments.

**Why a sidecar engine instead of linking llama.cpp directly?**
Crash isolation, trivial full unload (frees all RAM/VRAM), easy backend swapping and failover, and a simpler build. An embedded mode can be added later as an opt-in feature.

**Will it really run on any GPU?**
Every machine runs on CPU. Any GPU with a working Vulkan (or other supported backend) driver can accelerate. Kodai reports exactly what's active, and `kodai doctor --gpu` tells you how to fix what isn't. Users can also point Kodai at any external local server.

**Can a 3B model really be an autonomous coding agent?**
Not for everything, and Kodai doesn't pretend otherwise. The scaffolding (grammar-constrained calls, structural edits, tiny steps, verification, escalation) makes small models reliable for *well-scoped* tasks and lets you escalate hard steps to a bigger model cheaply.

**Is my code sent anywhere?**
Only to providers *you* configure. In local-only mode, nothing leaves your machine. Every outbound request is recorded in the Egress Ledger, with secrets tokenized before sending.

**Is the sandbox secure on Windows?**
It's weaker than Linux's. Kodai reports this honestly and offers container/VM mode for high-assurance use.

**Does Kodai collect telemetry?**
No.

**How is Kodai different from Aider/Cline/Claude Code/Cursor/OpenCode/etc.?**
Those tools are excellent and several inspired parts of this design. Kodai's focus is the combination of a **hard RAM budget, universal-GPU local inference with failover, scaffold adaptation for small models, and privacy/safety features built into the core**. See Section 3. (Check each project's current capabilities before making comparison claims.)

**Name collision?**
Before announcing publicly, check the name "Kodai" on GitHub, crates.io, PyPI, npm, and in trademark databases, and reserve the crate/package names early.


---

## Glossary

- **GGUF:** model file format used by llama.cpp.
- **Quantization (Q4_K_M, Q5, Q8…):** storing weights in fewer bits to save RAM.
- **KV cache:** attention key/value memory that grows with context length.
- **mmap:** memory-mapping a file so the OS pages it in lazily.
- **GBNF / grammar-constrained decoding:** forcing model output to match a formal grammar or JSON schema.
- **LSP:** Language Server Protocol. **MCP:** Model Context Protocol.
- **Landlock / seccomp / Seatbelt / AppContainer / Job Object:** OS sandboxing and process-control primitives.
- **Shadow Workspace:** isolated copy-on-write working copy used for trial runs.
- **Run Contract:** user-approved goal + budgets + permissions for an autonomous run.
- **Scaffold Dial:** 0 to 10 setting for how much structure the harness imposes.
- **Egress Ledger:** local record of everything sent to external services.
- **Blast radius:** the set of things a command could affect.
