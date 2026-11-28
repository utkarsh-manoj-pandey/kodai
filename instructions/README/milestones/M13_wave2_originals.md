# M13 — Wave 2 Originals (post-1.0): K21–K26

**Goal:** add the second wave of differentiating features. Build **one at a time**, each behind a config flag, each with its own acceptance tests and RAM impact measurement.

**Read first:** `03b_originals_wave2_K21-K26.md`, `03c` (K21–K26).

## Order (recommended)
1. **K23 Scope Guard (plan-aware)** — cheapest, immediate quality + safety win.
2. **K21 Resource Arbiter** — biggest LOW-RAM payoff on small machines (depends on K1, K9).
3. **K22 Trust Ladder** — reduces approval fatigue safely (depends on K13, K23).
4. **K26 Honeytokens & canaries** — adds tripwire layer (depends on K5, sandbox fake HOME).
5. **K25 Draft Pairing** — speed on weak hardware (depends on M10 tune).
6. **K24 LAN Mesh** — largest security surface; do last, off by default, with an external review.

## Per-feature checklist (copy for each)
- [ ] Design note + ADR (security implications, RAM cost estimate, cross-platform behavior).
- [ ] Trait seams in place; feature flag in config; default **off** unless trivially safe.
- [ ] Unit + property + integration tests; adversarial tests where relevant.
- [ ] `kodai doctor` probe; TUI/CLI surface; docs page.
- [ ] RAM/binary-size measured vs baseline (≤ 5% idle impact or justified).
- [ ] Works (or cleanly reports "unsupported") on Linux/macOS/Windows.
- [ ] `PROGRESS.md` updated.

## Special notes
- **K24 LAN Mesh:** require authenticated + encrypted channel; never expose unauthenticated endpoints; review the engine's RPC mode security posture before enabling; ship a loud warning in `doctor`; threat-model update in `docs/THREAT_MODEL.md`.
- **K26:** honeytokens must be unmistakably fake (`KODAI-HONEYTOKEN-` prefix), live only in the sandbox fake HOME, and never touch real credential files.
- **K22:** property test that `Deny` and tainted `Ask` can never be relaxed.
