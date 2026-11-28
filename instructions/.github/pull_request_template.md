## What & why
<!-- Describe the change and motivation. Link the milestone/Original (e.g. M05, K1). -->

## How tested
<!-- Commands run, OS(es), manual tests. Be honest about gaps. -->

## Checklist
- [ ] Builds & tests pass on Linux, macOS, Windows (CI)
- [ ] `cargo fmt`, `cargo clippy -D warnings` clean
- [ ] Tests added/updated (property/adversarial for safety code)
- [ ] **RAM impact**: idle/active RSS & binary size checked (state numbers or "no change")
- [ ] **Cross-platform**: behavior on all OSes considered; `doctor`/capability report updated
- [ ] **Safety**: permissions/sandbox/secrets implications reviewed
- [ ] Docs, `CHANGELOG.md`, `README/PROGRESS.md`, ADR (if architectural) updated
