# 17. Observability and audit

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

- **Structured logging** with `tracing` (JSON option), log levels, rotating files, **redaction layer** applied before write.
- **Metrics (local only):** tok/s, latency, retries, escalation counts, governor events, verification pass rates. Shown in the TUI and `kodai stats`.
- **Audit log** (hash-chained, append-only, Section 10.9) and **Flight Recorder** (K8).
- **Run receipts** (K13).
- **Debug bundle:** `kodai session export --redact` plus `kodai doctor --json`.
