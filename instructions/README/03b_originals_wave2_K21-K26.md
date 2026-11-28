# 03b. Kodai Originals, Wave 2 (K21–K26)

> Continuation of `03_kodai_originals_K1-K20.md`. Same format: **Problem → Design → Notes → Acceptance criteria**.
> Same honesty rule: **do not claim "world's first"** for any item without checking current projects at release time. Say "built in" or "designed for."
> Wave 2 items are scheduled for **M13** (post-1.0) unless noted, because they build on Wave 1 foundations. Their *hooks* (trait seams, event types) should exist earlier so they can be added without rewrites.

Every Original must serve at least one pillar of the motto: **LOW RAM**, **CROSS-PLATFORM**, **ANY GPU** (or safety).

---

## K21. Resource Arbiter: "take turns" scheduling between the model and heavy tools

**Pillar:** LOW RAM (and weak CPUs)

**Problem.** On a small machine, the LLM and the tools it triggers fight for the same RAM and cores: `cargo build`, `tsc`, `gradle`, `pytest`, and language servers can each use gigabytes. Running them while a 7B model is resident causes swapping, OOM kills, or 10x slowdowns. Most agents ignore this and just run everything at once.

**Design.** A **Resource Arbiter** schedules *phases* of work rather than letting everything overlap:

1. **Estimate** each tool's cost class before running it: `light` (grep, git status), `medium` (linter, unit tests), `heavy` (full build, large test suite, indexing). Estimates come from a built-in table, learned history of previous runs in this repo (peak RSS, duration), and optional `[arbiter.heavy_commands]` config.
2. **Decide a plan** using the live memory snapshot (K1):
   - If `free_ram − predicted_peak(tool) > safety_margin` → run concurrently.
   - Otherwise → **yield**: `Hibernate` the model (K9: snapshot KV prefix, stop engine), run the heavy tool with the freed memory, then reload the model (mmap + snapshot restore) and continue.
   - If hibernating is too slow for the step size, **throttle** the tool instead (limit jobs: `cargo -j`, `make -j`, `pytest -n`, `NODE_OPTIONS=--max-old-space-size`) via sandbox limits (Section 10.3).
3. **Serialize language servers**: at most N LSP processes alive (default 1); idle ones are killed.
4. **Learn**: record actual peak RSS/time per command signature in SQLite and refine estimates.

**Implementation notes.**
- Lives in `kodai-governor` (decision logic) with hooks in `kodai-tools` (cost class tagging) and `kodai-engine` (hibernate/restore).
- Tool cost metadata is part of `ToolSpec` (`cost_class`, `parallelism_hint`).
- All arbiter decisions are logged (flight recorder, K8) with the reason, so users understand *why* the model unloaded.
- User override: `kodai.toml` `[arbiter] mode = "auto" | "never_yield" | "always_yield"`.
- Windows/macOS/Linux: memory snapshots via `MemorySource` (K1) so logic is platform-independent and unit-testable with fakes.

**Acceptance criteria.**
- With a fake memory source simulating a 6 GB machine, a "heavy build" triggers yield → run → restore in the correct order (unit test).
- Real-world test on an 8 GB machine: build a medium Rust/TS project with a 7B Q4 model configured, without OOM or swap storm (manual test recorded in `docs/MANUAL_TESTS.md`).
- Restore after yield uses the KV snapshot when valid (verified by measuring prefill time).

---

## K22. Trust Ladder: earned autonomy per repo and per model

**Pillar:** Safety (and usability on small models)

**Problem.** Static permission modes (Plan / Ask / Auto) don't reflect reality: a strong model with a clean track record in *this* repo deserves more autonomy than a 3B model that just failed three edits. Users either approve everything (fatigue) or nothing (no autonomy).

**Design.** Kodai keeps a small **trust score** per `(model, repo, action class)` computed from measured outcomes:

- Verified-successful edits and test passes **increase** trust.
- Rejected diffs, reverted checkpoints, failed verifications, scope-guard hits (K23), and blocked commands **decrease** it.
- Trust is **bounded, decays with time**, and **never overrides hard denies** or the sandbox.

Trust only affects the *default of the `ask` tier* for **low-risk action classes** (for example: "edit files under `src/` matching the plan", "run `cargo test`"). Examples:
- New model + new repo → everything in `ask`.
- After N clean verified steps → low-risk edits auto-approved *within the Run Contract (K13)*.
- A single serious failure drops that class back to `ask`.

The TUI shows the ladder ("Trust: edits ▲▲▲△△, shell ▲△△△△") and explains each change. Users can freeze, reset, or cap the ladder (`[trust] max_level = 2`).

**Notes.**
- Stored in the per-repo SQLite DB (tiny). Exportable/importable, never uploaded.
- Never applies to: network access, package installs, deletes, writes outside the plan, anything after untrusted content (taint, Section 10.5).

**Acceptance criteria.**
- Simulated histories move levels up/down as specified (unit tests).
- Hard denies and taint-gated confirmations are never bypassed (property test over random trust levels).

---

## K23. Scope Guard: does the diff match the plan?

**Pillar:** Safety and quality (cheap to run)

**Problem.** Agents "helpfully" reformat unrelated files, rename things, touch lockfiles, or edit CI config while fixing a one-line bug. Small models do this a lot. Reviewing it costs the human time.

**Design.** Before a diff is presented/merged (end of a step, end of a run), the **Scope Guard** compares the **actual change set** to the **declared plan/contract**:

- Files/symbols touched vs. files/symbols the current plan step names (plus their direct dependents from the import graph).
- Detects: mass reformatting (whitespace-only hunks above a threshold), unrelated file edits, lockfile/CI/config changes, deleted tests, widened visibility, newly added dependencies, changed licenses/headers.
- Produces a **Scope Report**: *in scope*, *suspicious*, *out of scope* hunks, each with a reason.
- Policy: out-of-scope hunks require explicit approval (or are auto-dropped in Auto mode, configurable). The agent receives a short, precise message to correct itself ("You edited `Cargo.lock` — not part of step 3").

**Notes.** Pure static analysis using the index (K4/M4 infrastructure) and git diff; no model call needed (optionally a cheap model check for ambiguous cases).

**Acceptance criteria.**
- Benchmark fixtures with injected "scope creep" (reformat, extra files) are flagged with ≥ 95% recall (target) and low false-positive rate on honest diffs.
- Report generation < 100 ms for typical diffs (target).

---

## K24. LAN Mesh: pool spare machines for local inference (opt-in)

**Pillar:** ANY GPU and LOW RAM

**Problem.** A user with an old laptop with a GPU, a desktop, and a low-RAM main machine can't combine them. Cloud is the only way to get a bigger model.

**Design.** Optional **LAN Mesh** mode lets Kodai use other machines on a trusted network as **remote inference backends** for the local engine, using the engine's remote/RPC offload capabilities where available (llama.cpp has had an RPC backend; verify current status and flags), or a simple Kodai worker that exposes an OpenAI-compatible endpoint:

- `kodai mesh serve` on helper machines; `kodai mesh add <host>` on the main one.
- Capability exchange: each node reports devices, VRAM/RAM, backend, and measured speed (via `kodai tune`).
- Scheduler picks: single best node, or **layer split** across nodes when supported.
- Heterogeneous by design: node A (NVIDIA/CUDA), node B (AMD/Vulkan), node C (CPU-only).

**Security (critical).** Remote-inference endpoints are an attack surface (some engine RPC modes were not designed for untrusted networks).
- **Off by default.** Requires explicit enabling on both sides.
- **Mutual authentication and encryption** (e.g., pre-shared key + TLS, or tunnel through SSH/WireGuard). Never expose an unauthenticated endpoint on a non-loopback interface.
- Allow-list of peer IDs; clear warning in `doctor`.
- Egress Ledger (K5) records mesh traffic as "LAN" destinations; local-only mode may allow mesh if the user marks the LAN as trusted.

**Acceptance criteria.**
- Unauthenticated peers are rejected (test).
- Two-node demo (manual) runs a model that doesn't fit on either node alone *or* is faster than single-node, documented in `docs/MANUAL_TESTS.md`.
- Failure of a remote node triggers failover to local (K10).

---

## K25. Draft Pairing: automatic speculative-decoding setup

**Pillar:** LOW RAM and speed on weak hardware

**Problem.** Speculative decoding (a tiny "draft" model proposes tokens, the main model verifies) can make local generation noticeably faster, but it needs compatible model pairs and careful tuning, so almost nobody enables it.

**Design.** Kodai maintains a small compatibility table (tokenizer/vocab family) and, during `kodai tune`, **tests whether a draft pairing helps on this machine**:

- Candidate draft models: small models of the same family/tokenizer already present or recommended for download (user confirms size).
- Measures tok/s with and without the draft, plus extra RAM cost.
- Enables it only if net speedup exceeds a threshold *and* the RAM Governor (K1) budget allows.
- Disabled automatically under memory pressure (Orange/Red).

**Notes.** Depends on engine support for draft models (verify in the pinned engine version). If unsupported, the feature reports "unavailable" without error.

**Acceptance criteria.**
- Tuner correctly rejects pairings with incompatible vocabularies.
- Result is cached with the backend profile and invalidated on engine/model change.

---

## K26. Honeytokens and canaries: tripwires against injection and exfiltration

**Pillar:** Safety

**Problem.** Prompt-injection and exfiltration attempts are hard to detect by pattern matching alone.

**Design.** Kodai plants **decoy secrets** and **canary strings** where a misbehaving agent (or injected instruction) would go looking:

- **Honeytoken files** in the *sandbox view* of protected locations (for example a fake `~/.aws/credentials`, fake `.env` in the sandbox home) containing clearly fake, uniquely-tagged values. These are *not* real secrets and live only in the sandboxed environment.
- **Canary markers** inside untrusted-data envelopes (Section 10.5): a unique token per envelope. If that token appears in a *tool call argument*, *shell command*, or *outbound request*, it means untrusted content is being echoed into actions → alert and require confirmation (taint escalation).
- **Tripwire handling:** any read of a honeytoken file, or any appearance of a honeytoken/canary value in a command, network call, or model request, immediately: blocks the action, pauses the run, writes a high-severity audit event, and shows the user *what* triggered it and *which untrusted source* was in context.

**Notes.**
- Honeytokens must be unmistakably fake and never resemble real keys that third parties could misinterpret as leaked credentials (use a reserved, documented prefix, e.g. `KODAI-HONEYTOKEN-…`).
- Real secrets are still protected by the normal secrets machinery (K5); honeytokens are an *additional detection layer*.

**Acceptance criteria.**
- Injection test corpus (instruction text in README/webpage/MCP response asking to read credentials) triggers a tripwire or confirmation in ≥ 95% of cases (target) with zero real-secret exposure.
- Canary/honeytoken events appear in the audit log and run receipt.

---

## K27. Reserved for community proposals

Open an issue with the `original-proposal` label. Proposals must state which **motto pillar** they serve, a RAM-cost estimate, a cross-platform note, and an acceptance-test idea.
