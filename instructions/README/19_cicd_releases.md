# 19. CI/CD and releases

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

- GitHub Actions: build + test matrix, `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo deny check`, `cargo audit`, doc build, memory/binary-size checks, license check.
- Release pipeline: tag → build artifacts (all targets) → checksums + signatures (e.g., Sigstore/cosign or minisign) → SBOM → GitHub Release → package-manager PRs.
- Semantic versioning; `CHANGELOG.md` (Keep a Changelog); MSRV policy documented.
- Branching: `main` always releasable; short-lived feature branches; conventional commits.
- Dependabot/Renovate with security-update priority.
