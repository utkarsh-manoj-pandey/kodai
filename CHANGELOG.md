# Changelog
All notable changes to this project will be documented in this file. Format: [Keep a Changelog](https://keepachangelog.com/), versioning: [SemVer](https://semver.org/).

## [Unreleased]
- Specification written (see `instructions/README/`).
- **M00:** Created 19-crate Rust workspace, `kodai-core` (`Paths`, layered `Config` with safety-floor merge, bounded rotating `tracing` logger), `kodai` CLI (`--version`, `doctor`, `config`), GitHub Actions CI workflow, `CHECKER.md` compliance tracker (`scripts/update_checker.py`), and `push_to_github.py`.
- **M01:** Implemented `kodai-providers` (`LlmProvider`, `OpenAiCompatProvider` with SSE streaming, retries, `Retry-After`, and cancellation), `kodai-testutil` (`MockProvider`), `kodai-tools` (`list_dir`, `read_file`, `search`, `edit`, `write_file`, `finish`), `kodai-shadow` (`CheckpointManager` for git CLI + non-git snapshot store), `kodai-core` (`AgentLoop`, `SessionStore`, stable prompt & `<untrusted_data>` envelopes), and `kodai run` / `kodai undo` / `kodai session` / `kodai doctor --providers`.
