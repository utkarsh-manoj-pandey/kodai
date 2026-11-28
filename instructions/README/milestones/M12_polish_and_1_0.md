# M12 — Flight Recorder, Portable Mode, power/thermal, packaging, editor bridge, 1.0

**Goal:** production polish and a trustworthy 1.0 release.

**Read first:** `19_cicd_releases.md`, `11_cross_platform.md` §11.3, `03c` (K8, K15, K16).

## Deliverables
1. **Flight Recorder + replay (K8):** hash-chained JSONL+zstd, content-addressed payloads, `kodai session replay <id> [--offline|--model X]`, `kodai session export --redact`, `kodai audit verify` includes recorder chain.
2. **Portable Mode (K16):** `Paths` portable root, `--portable`/flag-file activation, no registry/home writes, encrypted-file secret store, relative paths in DB, filesystem-watch test.
3. **Power/thermal/battery (K15):** `PowerPolicy`, platform signal sources behind traits, throttle detector, no-op where unsupported.
4. **Packaging & distribution:** `cargo-dist` (or equivalent) archives + installers; Homebrew, Scoop, winget, AUR, Nix, `.deb`/`.rpm`; `curl | sh` and PowerShell installers with checksum verification and a "read it first" notice; self-update (`kodai update`, opt-in, signature-verified).
5. **Signing & supply chain:** signed releases (e.g. Sigstore/cosign or minisign), checksums, SBOM (CycloneDX/SPDX), `cargo-deny`/`cargo-audit` blocking in CI, reproducible-build attempt documented.
6. **Editor bridge:** minimal protocol server (LSP/ACP-style) + a thin VS Code extension (and notes for JetBrains/Neovim). Core remains headless-capable.
7. **Docs site:** mdBook or similar from `README/` + `docs/`: quickstart, install per OS, hardware guide, model recommendations (with caveat they age), safety model, FAQ, contributing, architecture, benchmark results.
8. **Benchmarks:** KodaiBench-mini results per model class + memory numbers, published with exact versions/hardware.
9. **Security review:** checklist-driven pass over sandbox, permissions, parser, redactor, plugin trust; fix or document all findings; publish `SECURITY.md` process; run fuzzers for extended time.
10. **1.0 checklist:** all prior milestones DONE or consciously deferred (documented), CI green, docs complete, licenses audited (`THIRD_PARTY_LICENSES.md`), name/trademark/package-name checks done.

## Tests
- Replay determinism golden tests; chain corruption detection.
- Portable mode: no writes outside root (watcher test on all OSes).
- Installer smoke tests on clean VMs/containers (per OS).
- Update signature verification negative tests.
- Long-run soak test (8 h headless with mock provider) with RSS stability assertion (no leaks).

## Definition of Done
- [ ] Clean-machine install → `kodai doctor` → `kodai models pull` → first task works on each OS following only the docs.
- [ ] Security review complete; no open high-severity findings.
- [ ] Release artifacts signed and verifiable; SBOM published.
- [ ] `CHANGELOG.md`, version tag, release notes.

## Out of scope
Wave 2 originals (M13).
