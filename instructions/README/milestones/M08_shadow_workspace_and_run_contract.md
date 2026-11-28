# M08 — Shadow Workspace + Run Contract + Auto mode

**Goal:** safe autonomy. Auto mode works in an isolated copy-on-write workspace under a user-approved **Run Contract** with enforced budgets, and ends with a **receipt**. Real working tree is touched only on accepted hunks.

**Read first:** `03c` (K7, K13, K23 basic), `13_ux_cli_tui.md`, `10_safety_security.md` §10.7.

## Deliverables
1. **`kodai-shadow`:** `ShadowStrategy` trait + `GitWorktree`, `Reflink`, `Hardlink`, `FullCopy` impls; runtime probing + selection; reports chosen strategy in UI/doctor. Build-dir handling (exclude/symlink/junction/copy-allowlist for needed ignored files like `.env.test`).
2. **Merge engine:** per-file diff vs base snapshot; **conflict detection** (real file changed since shadow creation → 3-way merge attempt via `similar`/diff3 or user prompt); atomic apply (M02 atomic write); checkpoint before merge.
3. **Hunk accept/reject UI** (extends M07 diff viewer): accept all / by file / by hunk; "drop out-of-scope hunks" shortcut (feeds Scope Guard).
4. **Run Contract (K13):** types, TOML templates, authoring flow (agent proposes in Plan mode → user edits/approves), `BudgetGate` enforced at the tool-call gate (time, tokens, cloud spend, RAM budget, files changed, commands, bytes). **Runtime-enforced, not prompt-enforced.**
5. **Auto mode:** run in shadow; tools operate on shadow paths; verifier runs in shadow; on success present diff for merge (or auto-merge only if `auto_merge = true` *and* contract allows *and* Scope Guard clean).
6. **Receipt:** `Receipt` JSON + human summary (changes, evidence = verification outputs, budgets used, unmet criteria, escalations, warnings). Always produced (drop guard + signal handler). `kodai session show <id> --receipt`.
7. **Scope Guard (basic, K23 subset):** whitespace-only/mass-reformat detection, lockfile/CI/manifest change flags, deleted-test flag. Plan-aware version arrives in M13.
8. **Blast-radius dry-run** using the shadow as overlay for non-trivial shell commands (K11 dynamic part).
9. CLI: `kodai run --mode auto --contract <file|template>`, `kodai contract new|list|show`, `kodai merge <session>`, `kodai discard <session>`.

## Tests
- Abandoned/failed run → real tree **byte-identical** (hash the whole tree before/after).
- Each strategy on each OS (runtime-skip with reason when unsupported); performance sanity on 10k-file fixture (< 3 s on SSD with best strategy; target).
- Merge conflict scenarios; partial hunk acceptance; CRLF files; binary files; file deletions/renames/mode changes.
- Budget exhaustion for each dimension ends run with a receipt.
- Crash safety: kill Kodai mid-run → no real-tree corruption; `kodai discard` cleans shadow dirs; stale shadows garbage-collected.

## Definition of Done
- [ ] Auto mode completes a multi-file fixture task end-to-end with receipt and merge.
- [ ] All budgets enforced and tested; receipt always emitted.
- [ ] Disk usage of shadows bounded and cleaned up (config `shadow.max_disk_mb`).
- [ ] `PROGRESS.md` updated.

## Pitfalls
- Windows: no reliable symlinks without privilege; junction/copy fallbacks; long paths; file locks on shadow cleanup (retry/backoff).
- Git worktrees share the object DB; make sure shadow commits don't pollute user branches (hidden refs, cleanup).
- Don't copy `target/`/`node_modules/` wholesale (RAM/disk) — see exclude strategy.

## Out of scope
Trust Ladder (M13), LAN Mesh (M13).
