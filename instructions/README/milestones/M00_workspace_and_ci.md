# M00 — Workspace skeleton, config, logging, CI

**Goal:** a compiling Cargo workspace with every planned crate present (mostly empty), a working `kodai` binary (`--version`, `doctor`), config/paths/logging foundations, and a green CI matrix on Linux, macOS, and Windows.

**Read first:** `22_repo_layout.md`, `14_configuration.md`, `11_cross_platform.md`, `21_ai_builder_rules.md`, `docs/STYLE_GUIDE.md`, `templates/*`.

## Why this matters
Every later milestone builds on these seams. Mistakes here (hard-coded paths, no `Paths` abstraction, no doctor probe registry) become expensive. Cross-platform CI from day one is how we keep the motto honest.

## Deliverables
1. **Workspace** `Cargo.toml` (from `templates/Cargo.workspace.toml`) with members `crates/*`. Create **all** crates from `22_repo_layout.md`, each with `lib.rs` containing a crate doc comment, `#![forbid(unsafe_code)]` (except `kodai-sandbox` and `kodai-engine`, which use `#![deny(unsafe_code)]` and allow-list specific modules later), and a placeholder test.
2. `rust-toolchain.toml` (stable, with `rustfmt` and `clippy` components), `rustfmt.toml`, `clippy.toml` if needed, `.gitignore` (Rust + `.kodai/` + `kodai-data/`), `.gitattributes` (`* text=auto eol=lf` with explicit exceptions for fixtures that test CRLF).
3. **`kodai-cli`** (binary `kodai`): `clap` derive; subcommands: `doctor`, `config path|show|validate`, hidden `version`. `--version` prints version, git hash if available, target triple.
4. **`Paths` abstraction** in `kodai-core::paths`: single source for config dir, data dir, cache dir, state dir, runtime dir, per-repo `.kodai/`. Uses the `directories` crate. Has a **portable** variant (struct supports it now; activation wired later, K16). **No code anywhere else may build these paths itself.**
5. **Config loader** in `kodai-core::config`: TOML with `serde`, `deny_unknown_fields`, precedence (defaults → global → project → env `KODAI_*` → CLI flags), a **validation** step with actionable errors, and the rule *"project config cannot loosen global safety settings"* (implement as a `merge_with_safety_floor` function with tests, even though few settings exist yet).
6. **Logging:** `tracing` + `tracing-subscriber`; human format by default, JSON with `--log-format json`; log file under state dir with rotation (size-capped!). A **redaction layer** stub (no-op now, but in the pipeline).
7. **Doctor probe registry** (`trait Probe`) in `kodai-cli` or `kodai-core`: initial probes: OS/arch, shell detection, git presence/version, RAM total/available (`sysinfo`), CPU cores/features, config validity, writable dirs. Output human + `--json`.
8. **CI** (`.github/workflows/ci.yml` from template): matrix Linux x86_64, Linux ARM64 (if runner label available), macOS (arm64; add Intel if available), Windows x86_64; steps: fmt, clippy `-D warnings`, test, `cargo deny check` (non-blocking on first run until config is tuned, then blocking), build release and upload artifact.
9. Repo files: `LICENSE` (MIT, already provided), `CONTRIBUTING.md`, `SECURITY.md`, `CODE_OF_CONDUCT.md`, PR/issue templates (provided).
10. `CHANGELOG.md` (Keep a Changelog).

## Task order
1. Create workspace + empty crates; make `cargo build --workspace` pass.
2. Add toolchain/lint/format config. Run fmt + clippy.
3. Implement `Paths`, `config`, `logging`.
4. Implement `doctor` + probes. Add `--json`.
5. Write tests (below).
6. Add CI, push, fix per-OS failures (expect Windows path/line-ending surprises).
7. Update `PROGRESS.md`.

## Interfaces (sketch)
```rust
pub struct Paths { pub config: PathBuf, pub data: PathBuf, pub cache: PathBuf, pub state: PathBuf, pub repo_dir: Option<PathBuf>, pub portable: bool }
impl Paths { pub fn discover(opts: &PathOpts) -> Result<Self, PathError>; }

pub struct Config { /* sections from 14_configuration.md, all Option<> / defaults */ }
pub fn load(paths: &Paths, workspace: Option<&Path>, env: &Env, cli: &CliOverrides) -> Result<Config, ConfigError>;

pub trait Probe { fn name(&self) -> &'static str; fn run(&self, ctx: &ProbeCtx) -> ProbeResult; }
pub struct ProbeResult { pub status: Status /*Ok|Warn|Fail|Unsupported*/, pub detail: String, pub fix: Option<String> }
```

## Tests
- `kodai --version` integration test (assert_cmd or std::process).
- Config precedence table test; unknown key rejected with helpful message; project cannot loosen safety floor.
- `Paths` tests with temp dirs and env overrides; portable variant.
- Doctor JSON output parses and contains expected probe names.
- Log file rotation cap test.

## Definition of Done
- [ ] CI green on all matrix entries.
- [ ] `kodai doctor` runs and prints sensible info on all three OSes.
- [ ] No direct path-building outside `Paths` (grep check in CI or clippy lint via `disallowed-methods` for `dirs::*`).
- [ ] Docs: `docs/ARCHITECTURE.md` stub linking to the spec.
- [ ] `PROGRESS.md` updated.

## Pitfalls
- Windows: `cargo test` with paths containing spaces; CRLF in snapshot tests (normalize in test helpers); `\\?\` prefixes from `canonicalize` (use `dunce` or normalize helper; record ADR).
- Don't add heavy dependencies yet (no tokio features beyond what's needed; no reqwest until M1).
- Binary size baseline: record `ls -l target/release/kodai` in `PROGRESS.md` for future comparison.

## Out of scope
Anything touching models, tools, sandbox, TUI.
