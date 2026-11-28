# M02 — Safety core v1

**Goal:** make autonomous operation *defensible*: path confinement, protected paths, permission engine, structural command parsing, limits, kill switch, and a tamper-evident audit log. Sandboxing (OS-level) comes in M06; M02 builds the policy brain that M06 enforces.

**Read first:** `10_safety_security.md` (all), `docs/THREAT_MODEL.md`, `11_cross_platform.md` (path pitfalls), `docs/PROMPT_TEMPLATES.md` (untrusted envelope).

## Deliverables

### 1. Path safety (`kodai-safety::paths`)
```rust
pub enum Access { Read, Write, Create, Delete, Exec }
pub struct SafePath { /* canonical absolute path inside allowed roots; opaque */ }
pub fn resolve(ws: &Workspace, input: &str, access: Access) -> Result<SafePath, PathDenied>;
```
- Resolve relative to workspace; reject NUL bytes, absurd lengths, and unsupported schemes.
- **Canonicalize** and verify containment in an allowed root. Handle: `..`, symlinks (Unix), **junctions and reparse points** (Windows), `\\?\` prefixes, UNC paths, drive-relative paths (`C:foo`), **Alternate Data Streams** (`file.txt:stream`), **8.3 short names**, reserved device names (`CON`, `NUL`, `COM1`…), trailing dots/spaces, case-insensitive FS (Windows/macOS default), Unicode normalization (NFC/NFD).
- For existing paths use `open` with no-follow semantics where possible and re-verify after open (TOCTOU hardening): Linux `openat2(RESOLVE_BENEATH)` if available (feature-detect), else canonicalize-then-compare plus fstat identity check; Windows: open handle then `GetFinalPathNameByHandle` compare.
- **Protected path list** (`rules/protected_paths.toml`, data-driven, per-OS): see §10.1. Deny wins over allow. Kodai's own config/audit dirs protected from tool writes.
- **Read-before-write registry:** map `path → (hash, mtime, size)` recorded at read/create; `edit`/`write` require a matching record; mismatch → `ExternalChange` error with guidance to re-read.
- **Atomic writes:** temp file in same dir → fsync → rename (Windows: `ReplaceFileW`/`MoveFileEx` semantics; handle sharing violations with bounded retry). Preserve permissions, line endings, BOM, encoding.

### 2. Permission engine (`kodai-safety::permissions`)
- Rule DSL as in §10.2 (TOML). Parse + validate at load (reject contradictions, warn on shadowed rules).
- `fn decide(req: &ActionRequest, ctx: &PolicyCtx) -> Decision { Allow, Ask(Reason), Deny(Reason) }`.
- **Deny-wins, most-specific-match** resolution; autonomy modes as rule bundles (Plan/Ask/Auto); scopes (once/session/project/global) with persisted project-scoped approvals stored **with the exact rule text** and a hash of the rule file.
- **Taint tracking** (`TaintState`): set when untrusted external content (web, MCP, unknown file outside the workspace, tool output marked untrusted) enters context; when tainted, sensitive classes (network, shell with side effects, writes outside the plan, secret reads) are forced to `Ask` regardless of rules. Taint decays only on explicit user confirmation or new step boundary per policy (document the choice in an ADR).

### 3. Command parser (`kodai-safety::cmdparse`)
- Output: `ParsedCommand { simple: Vec<SimpleCommand{argv, env, redirects, cwd_hint}>, constructs: {pipes, and_or, subshell, subst, heredoc, background, eval_like}, shell: Shell, confidence }`.
- **bash/sh/zsh:** parse with a real grammar (consider `tree-sitter-bash`, already in the dep family, or a well-maintained shell parser crate; record ADR). **PowerShell and cmd.exe:** conservative tokenizers; anything not confidently parsed → `confidence = Low` → `Ask`.
- Detect nested execution: `bash -c`, `sh -c`, `powershell -Command`, `eval`, `xargs`, `find -exec`, `python -c`, `node -e`, pipes into `sh`, `curl | sh`, `iwr | iex`. Recursively parse inner strings when possible.
- Classify via **command knowledge base** `rules/commands.toml` (also used by K11 later): per command: effects (read/write/delete/network/exec/priv), dangerous flags, package-manager flags.
- **Deny list** (examples; configurable): privilege escalation (`sudo`, `su`, `doas`, `runas`), disk/format tools, recursive deletes targeting root/home/outside workspace, fork-bomb patterns, persistence (cron/at/launchd/schtasks/reg add Run keys/startup folders), disabling security tools, history/credential dumping, `curl|sh` patterns, `chmod -R 777 /`.

### 4. Limits and kill switch
- `Budget` struct enforced at the tool-call gate: steps, tokens, wall-clock, files changed, commands run, bytes written.
- **Loop detector:** hash `(tool, normalized args, result digest)`; N repeats within window → stop/escalate; detect A→B→A edit oscillation.
- **Ctrl+C:** first press cancels the current generation and signals the child process **tree**; second press force-kills; `kodai stop` from another terminal via a small control socket/pipe (named pipe on Windows, unix socket elsewhere), permission-restricted to the current user.
  - Unix: spawn children in new process group/session; `killpg`.
  - Windows: **Job Object** with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`; assign child before it runs (create suspended or use `CREATE_BREAKAWAY` correctly). Isolate this in an approved `unsafe` module with `// SAFETY:` comments.

### 5. Audit log (`kodai-ledger::audit`)
- Append-only JSONL, hash-chained: `hash = blake3(prev_hash || canonical_json(event))`; file opened append-only; periodic fsync; size-capped rotation with chain continuity (carry last hash into next file's header).
- Events: tool request/decision/result summary, approvals (who/what/rule), policy denials, budget stops, taint transitions, config changes.
- `kodai audit show [--since]`, `kodai audit verify` (detects truncation/modification).
- Redaction layer from M0 is applied before write.

## Tests (heavy; this is the security core)
- **Path adversarial suite** per OS: symlink/junction escapes, `..` variants, mixed separators, Unicode lookalikes, ADS, short names, reserved names, case tricks, race (TOCTOU) simulation (swap symlink between check and use).
- **Property tests** (`proptest`): for any generated path string, `resolve` result (if Ok) is inside allowed roots after canonicalization.
- **Command parser:** 300+ table cases (bash/PowerShell/cmd) with expected classification; **fuzz target** (`cargo-fuzz`): never panics, always returns a `Decision`.
- Permission engine: precedence tests; deny-wins property; taint forcing `Ask`.
- Audit: tamper detection (flip a byte, delete a line, truncate).
- Kill switch: spawn a process tree (shell → child → grandchild sleeping) and verify all die on all OSes.

## Definition of Done
- [ ] All suites pass on Linux/macOS/Windows CI.
- [ ] Fuzz targets exist and run for ≥ 60 s in CI nightly (or locally with documented results).
- [ ] `docs/sandbox-matrix.md` stub created listing what M06 must enforce.
- [ ] `PROGRESS.md` updated; ADRs: parser choice, taint decay, junction handling.

## Pitfalls
- Don't implement security with regex on raw command strings. Parse first, then classify.
- Never "fix up" a path by string manipulation; always canonicalize and compare components.
- Don't rely on `std::fs::canonicalize` alone on Windows (UNC/`\\?\`); wrap and test.
- Approval persistence must not allow *widening*: store exact rules, re-validate on load.

## Out of scope
OS sandbox (M06), blast-radius preview (M07), honeytokens (M13).
