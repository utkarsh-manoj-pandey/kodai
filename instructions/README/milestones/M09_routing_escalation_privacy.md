# M09 — Routing, escalation, privacy (Egress Ledger, redaction), native cloud providers

**Goal:** make cloud usage *cheap, minimal, and transparent*; make local-only mode provable; add Anthropic and Gemini native providers.

**Read first:** `05_provider_layer.md` §5.4, `03c` (K5, K6), `10_safety_security.md` §10.4, §10.6.

## Deliverables
1. **Router** (`kodai-providers::router`): policy from config (`[routing]`), capability-aware selection (context size, tools, quality tier, privacy class), fallback chains, cost caps (per task/day), reasons logged. **Local-only mode** hard-enforced at the **HTTP client factory** level: any non-loopback/non-allowlisted-LAN request in local-only mode is a bug → returns error + test.
2. **Escalation Briefs (K6):** `EscalationBrief` builder, trigger conditions, application through the edit compiler + verifier, handoff back; cost/tokens shown; templates in `docs/PROMPT_TEMPLATES.md`.
3. **Egress Ledger (K5):** every outbound request logged (destination, tokens, cost, payload hash, redaction count); payload storage in flight record (compressed); `kodai ledger` command + TUI panel; **Pre-send Preview** with approval.
4. **Redactor + Secret Tokenization (K5):** rules data file, entropy detector, path rules, placeholder scheme (HMAC per session), restore-only-into-local-edits rule, zeroize secrets in memory, allowlist handling. Red-team corpus in `evals/redteam/secrets/`.
5. **Context Diet** mode for cloud payloads.
6. **Native providers:** Anthropic Messages API and Google Gemini API adapters (streaming, tool-use mapping, usage/cost accounting, error mapping). Verify current API shapes from official docs before coding; don't rely on memory.
7. **Keychain integration:** `keyring` for API keys; `kodai auth set|remove|list <provider>`; encrypted-file fallback (passphrase) for headless; config stores only `keychain:` references.
8. **Cost accounting:** price table in config (user-editable; no baked-in prices that go stale silently), per-request/session/day totals, hard caps.
9. **Proxy/TLS options:** system proxy support, custom CA bundle, optional pinning for configured hosts.

## Tests
- Mock-server test asserting **every** outbound request has a ledger row; zero unlogged traffic in local-only mode (including DNS-free assertion by using a deny-all HTTP client).
- Red-team secret corpus: ≥ 95% detection target; zero secrets in outbound payloads in tests; round-trip restore; false-positive review list.
- Router decision tables; cost cap enforcement; fallback on 429/5xx/timeouts.
- Escalation brief size vs full transcript (≥ 5× smaller target) on eval tasks.
- Provider adapters against recorded fixtures (VCR-style) + optional live tests behind env flags.

## Definition of Done
- [ ] Local-only mode proven by tests; cloud calls fully ledgered.
- [ ] Escalation works end-to-end (small local → cloud step → back).
- [ ] Anthropic + Gemini providers pass the shared provider conformance test suite.
- [ ] `PROGRESS.md` updated; ADRs: redaction placeholder scheme, keychain fallback.

## Pitfalls
- Never put secrets into error messages/logs; run logs through the redactor.
- Streaming + redaction: restore placeholders only after the full edit payload is assembled and validated.
- Price tables go stale: show "estimate" and let users override.

## Out of scope
Trust Ladder, honeytokens (M13).
