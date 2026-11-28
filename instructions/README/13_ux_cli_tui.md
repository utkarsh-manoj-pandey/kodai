# 13. User experience: modes, CLI, TUI

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

### 13.1 Autonomy modes

| Mode | Behavior |
|---|---|
| **Plan** | Read-only. Explores, reasons, produces a plan and (optionally) a Run Contract. Cannot modify anything. |
| **Ask** (default) | Can propose edits/commands; each risky action needs approval (with Blast-Radius). |
| **Auto** | Works in the Shadow Workspace (K7) within the Run Contract (K13), sandbox, and permission rules; asks only for classes marked `ask`. |

### 13.2 CLI reference (planned)

```text
kodai                          # open interactive TUI in current repo
kodai run "<task>"             # headless run (supports --mode, --contract, --json)
kodai plan "<task>"            # plan only
kodai doctor [--gpu] [--json]  # self-diagnosis (K19)
kodai tune                     # hardware auto-tuning (K10)
kodai engine list|install|use|bench|remove
kodai models list|pull|rm|gc|exam <model>        # (K2)
kodai session list|resume|replay|export|rm       # (K8)
kodai undo [--to <checkpoint>]
kodai ledger [--since <t>]     # Egress Ledger (K5)
kodai lessons list|add|edit|rm # (K12)
kodai docs install|search|rm   # (K14)
kodai audit show|verify
kodai config show|edit|validate|path
kodai mcp list|add|remove|trust
kodai plugin list|install|remove
kodai explain-context          # Token X-ray (K18)
kodai stop                     # kill active run from another terminal
kodai update                   # opt-in self-update
kodai completions <shell>
kodai --portable ...           # K16
```

Global flags: `--workspace`, `--profile`, `--local-only`, `--no-network`, `--budget-*`, `--yes` (only with explicit policy), `--json`, `--log-level`, `--config`.

### 13.3 TUI layout (ratatui)

```text
┌ KODAI ─ repo: myproj ─ mode: ASK ─ model: qwen-coder-7b (local, Vulkan GPU 78%) ┐
│ ┌ Conversation / Steps ───────────────────────┐ ┌ Context X-ray ─────────────┐ │
│ │ ✔ 1. Read src/users.rs                      │ │ system      1.1k           │ │
│ │ ▶ 2. Add pagination params                  │ │ repo map    1.8k           │ │
│ │   edit: replace_symbol_body list_users      │ │ snippets    2.4k           │ │
│ │   ⚠ verify: cargo check → 2 errors          │ │ history     0.9k           │ │
│ │ ○ 3. Update tests                           │ │ free        5.9k / 12k     │ │
│ └─────────────────────────────────────────────┘ └────────────────────────────┘ │
│ ┌ Diff preview ─────────────────────────────────────────────────────────────┐  │
│ │ - pub fn list_users() -> Vec<User> {                                      │  │
│ │ + pub fn list_users(page: u32, per: u32) -> Vec<User> {                   │  │
│ └───────────────────────────────────────────────────────────────────────────┘  │
│ RAM: agent 38MB · engine 4.6GB · budget 6.0GB ▓▓▓▓▓▓▓▓░░  Cloud: $0.00  ⏱ 02:14 │
│ > _                                    [Tab] mode  [^C] stop  [^Z] undo  [?]   │
└────────────────────────────────────────────────────────────────────────────────┘
```

### 13.4 Slash commands (in TUI/REPL)

`/plan` `/auto` `/ask` `/model` `/escalate` `/undo` `/redo` `/checkpoint` `/diff` `/accept` `/reject` `/contract` `/budget` `/context` `/pin` `/evict` `/learn` `/lessons` `/docs` `/ledger` `/doctor` `/compact` `/clear` `/help`

### 13.5 Accessibility and ergonomics

- Works over SSH and in minimal terminals; `NO_COLOR`; screen-reader-friendly linear output mode (`--plain`).
- Clear, short error messages with a suggested next action.
- All interactive prompts have non-interactive equivalents (flags/config) for CI.
