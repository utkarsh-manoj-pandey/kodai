# Security Policy

Kodai runs commands and edits files on your machine, so security reports are taken seriously.

## Reporting a vulnerability
Please **do not** open a public issue. Use GitHub's **private vulnerability reporting** (Security tab → "Report a vulnerability") for this repository. Include: affected version/commit, OS, reproduction steps, and impact.

Target response times:
- **Acknowledgement:** within 3–5 business days.
- **Initial triage / status update:** within 10 business days.
- **Remediation & disclosure:** coordinated privately with the reporter once a fix is ready.

## Scope (high priority)
Sandbox escapes, permission/policy bypass, path-confinement bypass, secret leakage (logs, prompts, ledger), prompt-injection leading to unapproved actions, supply-chain issues (updater, engine/model download verification), and audit-log tampering.

## Supported versions
Only the latest release (and `main`) receive fixes until 1.0 is established.

## Known limitations (documented, not vulnerabilities)
See `instructions/README/docs/THREAT_MODEL.md` §6 and `docs/sandbox-matrix.md`: weaker Windows sandbox confinement (OS sandbox arrives in M06), best-effort command analysis, and redaction cannot detect every secret format.
