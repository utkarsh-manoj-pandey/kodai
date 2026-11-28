# M07 — UX: TUI, modes, slash commands, Blast-Radius Preview, Token X-ray

**Goal:** a pleasant, low-RAM interactive experience on all terminals, plus the "approval that humans can actually evaluate" feature (K11) and context transparency (K18).

**Read first:** `13_ux_cli_tui.md`, `03c` (K11, K18), `docs/STYLE_GUIDE.md`.

## Deliverables
1. **TUI (`kodai-tui`)** with `ratatui` + `crossterm`: panes per the layout in §13.3 — conversation/steps, diff preview, context X-ray, status bar (mode, model, backend + offload %, RAM meter, cloud spend, elapsed). Keyboard-first, mouse optional. Resizes cleanly. **Redraw only on change** (RAM/CPU friendly); bounded scrollback.
2. **Autonomy modes** (Plan/Ask/Auto-stub): `Tab` cycles; Plan is truly read-only (tools filtered at the tool registry level, not by prompt).
3. **Slash commands** (§13.4) — registry pattern so later milestones add commands without touching core UI code.
4. **Approval UI** with diff viewer (unified + side-by-side if width allows), hunk-level accept/reject, "explain this action" (asks the model or uses static explanation), per-session "always allow this rule" with the rule text shown.
5. **Blast-Radius Preview (K11, static part):** `BlastReport` pipeline per `03c`, shown in approval prompts for shell commands; package-install checks with typosquat/age heuristics (offline heuristics first: edit distance to popular names list shipped as data; registry lookups only if network allowed).
6. **Token X-ray (K18):** panel + `kodai explain-context`; `/pin`, `/evict`.
7. **Plain/headless mode:** `--plain` line-oriented output (screen-reader friendly), `NO_COLOR` respected, non-TTY auto-detect; `--json` event stream for CI.
8. **Session UX:** resume picker, checkpoint list, `/undo`, `/redo` where feasible.
9. **Error presentation:** consistent style (what/why/try), no panics reaching the user; panic hook restores terminal state and writes crash report **locally** (no upload).
10. **Accessibility:** color-blind-safe default theme, no color-only signals, configurable keybindings (config file).

## Tests
- Snapshot tests of rendered frames (`insta` + `ratatui::backend::TestBackend`) for key screens.
- Slash-command registry tests; approval-flow state machine tests.
- Blast-radius golden tests (≥ 100 commands incl. PowerShell/cmd).
- Terminal restoration on panic/Ctrl+C (PTY test where feasible).
- Manual matrix: Windows Terminal, PowerShell console, macOS Terminal/iTerm, GNOME Terminal, tmux, SSH.

## Definition of Done
- [ ] End-to-end task usable in TUI and `--plain` on all three OSes.
- [ ] TUI idle CPU ≈ 0% and RSS delta small (record numbers).
- [ ] Blast-radius preview shown for every shell approval.
- [ ] `PROGRESS.md` updated.

## Pitfalls
- Windows legacy console quirks (ConPTY vs old conhost); test both.
- Unicode width/emoji alignment; keep UI ASCII-safe fallback.
- Don't block the UI thread on model streaming; use bounded channels.

## Out of scope
Editor integration (M12), hunk UI for shadow merges (M08 extends this UI).
