# Contributing to Kodai

Thanks for helping! Kodai is MIT-licensed and built around three pillars: **low RAM**, **cross-platform**, **any GPU**.

## Ground rules
- Read `instructions/README/00_START_HERE.md` and `instructions/README/21_ai_builder_rules.md` (they apply to humans too).
- Every PR states its **RAM impact**, **cross-platform impact**, and **safety impact** (see the PR template).
- Tests ship with code. Safety-critical code needs adversarial/property tests.
- No telemetry, no hidden network calls, no secrets in the repo.
- Keep dependencies minimal; justify new ones (purpose, license, size/RAM cost).

## Dev setup
Requires Rust `1.91+` (`rust-toolchain.toml` tracks `stable`).
```bash
git clone https://github.com/utkarsh-manoj-pandey/kodai.git && cd kodai
cargo build
cargo test --workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo doc --workspace --no-deps
cargo deny check   # optional locally, enforced in CI (`cargo install cargo-deny`)
```

## Commits
Conventional Commits (`feat(engine): …`). One logical change per commit.

## Licensing
By contributing you agree your contribution is licensed under the MIT License. Sign off commits (`git commit -s`) to certify the Developer Certificate of Origin.

## Proposing an "Original" feature
Open an issue using the *Original feature proposal* template. State the pillar served, RAM cost, cross-platform notes, and an acceptance test idea.

## Hardware testing
GPU/OS-specific results are very welcome: follow [`docs/MANUAL_TESTS.md`](docs/MANUAL_TESTS.md) and attach results (use the `needs-hardware-testing` label).

## Code of Conduct
Participation is governed by [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md).
