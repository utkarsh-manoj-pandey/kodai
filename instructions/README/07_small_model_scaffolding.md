# 7. Making small models work: scaffolding

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

The harness is responsible for reliability. Techniques (all driven by the Scaffold Dial, K3):

1. **Grammar-constrained decoding.** Use GBNF / JSON-schema constraints so tool calls and edit intents are *always* syntactically valid, even from a 1B to 3B model.
2. **Edit formats ranked by reliability for small models:** Structural intents (K4), then search/replace blocks, then small unified diffs, then whole-file rewrite only for tiny files.
3. **Task decomposition.** A planner produces a short checklist; each step runs with a fresh, tiny context containing only what that step needs.
4. **Verification loop** (K17) after each edit; trimmed errors fed back.
5. **Self-repair with caps.** Limited retries with progressively more explicit error context, then escalate (K6).
6. **Prompt families.** Per-model-family templates (Qwen, DeepSeek, Llama, Mistral, Gemma, Phi, etc.) using the model's *own chat template* (read from GGUF metadata where available).
7. **Few-shot injection** of one or two canonical examples of the output format for weak models (token-capped, removed for strong ones).
8. **Output sanitation.** Strip reasoning tags, markdown fences, and chatter before parsing; tolerate known quirks per model family.
9. **Determinism where it helps.** Low temperature for edits; fixed seeds in evals and replay.
10. **Self-consistency check (optional).** For critical steps on small models, sample twice and compare, or ask a cheap verifier prompt ("does this diff accomplish X?") before applying.
