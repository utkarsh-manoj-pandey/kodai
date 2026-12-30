# Security Policy

Kodai runs commands and edits files on your machine, so security reports are taken seriously.

## Reporting a vulnerability
Please **do not** open a public issue. Use GitHub's **private vulnerability reporting** (Security tab → "Report a vulnerability") for this repository. Include: affected version/commit, OS, reproduction steps, impact.

We aim to acknowledge reports within a few days and coordinate disclosure with you. (Set realistic response targets once maintainers are known.)

## Scope (high priority)
Sandbox escapes, permission/policy bypass, path-confinement bypass, secret leakage (logs, prompts, ledger), prompt-injection leading to unapproved actions, supply-chain issues (updater, engine/model download verification), audit-log tampering.

## Supported versions
Only the latest release (and `main`) receive fixes until 1.0 is established.

## Known limitations (documented, not vulnerabilities)
See `instructions/README/docs/THREAT_MODEL.md` §6: weaker Windows sandbox confinement, best-effort command analysis, redaction cannot detect every secret format.
