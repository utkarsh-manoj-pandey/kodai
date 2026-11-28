# 18. Testing and evaluation

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

### 18.1 Test layers

| Layer | Tools | What |
|---|---|---|
| Unit | `cargo test` | Pure logic: budgeter, permission matching, path canonicalization, governor state machine, edit compiler. |
| Property | `proptest` | Edit Intents never produce unparsable output; path checks never allow escapes. |
| Golden / snapshot | `insta` | Prompts per scaffold-dial level; TUI frames; replay determinism. |
| Fuzz | `cargo-fuzz` | Command parser, patch applier, secret detector, config parser. |
| Integration | real temp repos | Full agent loop with a **mock provider** (scripted model outputs). |
| Sandbox escape suite | adversarial corpus | Symlink/junction tricks, `..`, env leaks, fork bombs, network attempts, per OS. |
| Cross-platform | CI matrix | Same suite on Linux/macOS/Windows. |
| Resource | RSS sampler | Memory regression (Section 12.3). |
| Fault injection | kill/stall engine | Hot failover (K10), governor Red path (K1). |

### 18.2 Evaluation (quality)

- **KodaiBench-mini:** a small, in-repo suite of realistic tasks (fix failing test, add feature, refactor, multi-file rename) across several languages, each with an automatic pass/fail check. Runs in minutes on a laptop.
- Optionally run external benchmarks (e.g., subsets of SWE-bench-style tasks) via the Python harness.
- Report per model: pass rate, tokens, wall time, **peak RAM**, escalation rate, cost. Publish results in `/docs/benchmarks` with exact versions and hardware.
- Any change to prompts/scaffolding must show **no regression** on the mini-suite.
