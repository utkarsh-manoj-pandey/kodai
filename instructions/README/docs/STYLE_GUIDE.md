# Style Guide

## Rust
- Edition/MSRV set in workspace manifest; document in README.
- `cargo fmt` (default rustfmt), `clippy -D warnings`. Allow lints locally only with a comment explaining why.
- Modules < ~500 lines; split by responsibility. Public items documented (`///`) with examples where useful.
- Errors: libraries use `thiserror` enums with context fields; binaries use `anyhow` at the edge. Never `unwrap`/`expect` in non-test code (use `?`; for provably-infallible cases use `expect("invariant: …")` **only** with an invariant comment and tests, and prefer restructuring).
- No `unsafe` outside approved modules. Each `unsafe` block has `// SAFETY:` explaining invariants; each module with `unsafe` has tests and is listed in `docs/UNSAFE_REGISTRY.md`.
- Async: Tokio with small worker pool; **bounded** channels; no `block_on` inside async; cancellation via `CancellationToken`; every long operation is cancellable.
- Prefer `&str`/`Cow` and streaming over cloning big buffers. State max sizes in constants (`const MAX_TOOL_OUTPUT_BYTES: usize = …`).
- Platform code: `#[cfg(target_os = "…")]` in dedicated modules + a fallback module returning `Unsupported` capabilities.
- Logging: `tracing` with structured fields; no `println!` in library code; never log secrets.
- Serialization: `serde` with `deny_unknown_fields` for config; versioned formats for anything persisted.
- Tests: unit next to code; integration in `tests/`; property tests for parsers/paths; snapshot tests with `insta`; use `tempfile`; no tests that depend on the user's real home dir or network.

## Error message format
```
<what happened>
Why: <cause, if known>
Try: <specific next step or command>
```
Example: `Could not start the inference engine (Vulkan).` / `Why: no Vulkan device found.` / `Try: run 'kodai doctor --gpu' or use the CPU backend: 'kodai engine use cpu'.`

## CLI conventions
- Subcommand-based (`kodai <noun> <verb>`), `--json` for machine output, exit codes: `0` ok, `1` generic failure, `2` usage error, `3` blocked by policy, `4` budget exhausted, `130` interrupted.
- Respect `NO_COLOR`; detect TTY; never prompt when stdin is not a TTY (fail with guidance).

## Commits and PRs
- Conventional Commits: `feat(engine): …`, `fix(safety): …`, `docs: …`, `test: …`, `refactor: …`, `perf: …`, `build: …`, `ci: …`.
- One logical change per commit; PR description uses the template (what/why/tests/RAM-impact/cross-platform/safety).
- Update `CHANGELOG.md` for user-visible changes.

## Docs
- Plain, direct language. No hype; no "world's first/only". State measurements with hardware and versions.
- Every feature doc: what it does, how to enable, limits, platform notes.

## Naming
- Crates `kodai-*`, types `UpperCamelCase`, functions `snake_case`, config keys `snake_case`, env vars `KODAI_*`.
