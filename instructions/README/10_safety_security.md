# 10. Safety, security, and restrictions

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

> **Threat model.** Assume the model can be wrong, manipulated by prompt injection, or confused. Assume files, web pages, dependencies, and MCP servers can be hostile. Assume users are busy and will click "allow." Therefore: **enforce restrictions in code and the OS, never only in prompts.**

### 10.1 Filesystem

- **Workspace confinement** by default. Canonicalize every path; reject `..` escapes and symlink/junction escapes (resolve before checking; re-check after resolving at use time to avoid TOCTOU where feasible).
- **Protected paths (deny by default, configurable):** `.git/` internals, `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.config/**` credential stores, browser profiles, OS keychains, `/etc`, `/sys`, `/proc`, `C:\Windows`, `C:\Program Files`, `.env*`, `*.pem`, `*.key`, `id_*`, shell rc files, and Kodai's own config/audit logs.
- **Read-before-write** and **external-change detection** (hash compare).
- **Case-insensitivity and Unicode normalization** handled (Windows/macOS) so `.GIT`/lookalike tricks don't bypass checks.
- Writes limited by size and count; binary file writes require approval.

### 10.2 Permission engine

Three tiers with a **deny-wins** rule and **most-specific-match** resolution:

```toml
# Example rules (kodai.toml)
[[permissions.rules]]
tool = "shell"
argv0 = "git"
args_prefix = ["status"]
decision = "allow"

[[permissions.rules]]
tool = "shell"
argv0 = "cargo"
args_prefix = ["test"]
decision = "allow"

[[permissions.rules]]
tool = "shell"
argv0 = "npm"
args_prefix = ["install"]
decision = "ask"            # supply-chain risk

[[permissions.rules]]
tool = "shell"
any_of_argv0 = ["sudo", "su", "mkfs", "dd", "format", "diskpart", "shutdown"]
decision = "deny"

[[permissions.rules]]
tool = "write_file"
path_glob = "**/.github/workflows/**"
decision = "ask"
```

- Decisions: `allow` (run), `ask` (prompt with Blast-Radius, K11), `deny` (never; model is told why).
- **Scopes:** once / session / project (persisted) / global. Project-scoped "allow" never silently widens beyond the exact rule shown.
- **Autonomy modes** pre-set rule bundles: *Plan* (everything mutating is denied), *Ask* (default), *Auto* (sandboxed allow-list plus asks for risky classes).
- **Structural command parsing** (not regex-only): parse shell syntax (bash/zsh/sh, PowerShell, cmd) to identify every command in pipelines, `&&`/`;`, subshells, command substitution, redirects, here-docs, and `eval`/`bash -c` nesting. **Unparseable commands default to `ask`.**
- Known-dangerous patterns are *denied or escalated*: `rm -rf /` and variants, recursive deletes outside workspace, `curl|sh` / `iwr|iex`, fork bombs, disk/format tools, history/credential exfiltration, privilege escalation, persistence mechanisms (cron, launchd, scheduled tasks, startup entries), disabling security tooling.

### 10.3 Command execution sandbox (per OS)

Implement the `Sandbox` trait per platform and **report capability honestly** (`kodai doctor`).

| OS | Mechanism | Notes |
|---|---|---|
| **Linux** | **Landlock** (filesystem) + **seccomp** (syscalls) + namespaces/**bubblewrap** where available; cgroups v2 for CPU/RAM limits | Strongest; degrade gracefully on old kernels and say so. |
| **macOS** | **Seatbelt** (`sandbox-exec` profiles) | The tool is deprecated-but-functional; isolate behind the trait so it can be swapped. Use `setrlimit` for limits. |
| **Windows** | **Restricted tokens / AppContainer / Job Objects** (process limits, kill-on-close) | Weaker FS isolation than Linux; **document the gap**; recommend container mode for high-assurance use. |
| **Any (optional)** | **Container/VM mode** (Docker/Podman, or a lightweight VM) | Maximum isolation; opt-in; auto-detect runtime. |

Per-command limits (all enforced by the runtime): wall-clock timeout, CPU time, memory cap, process-count cap, output-size cap, no TTY inheritance, scrubbed environment (allow-listed env vars only; secrets never inherited), working directory pinned to workspace/shadow workspace.

### 10.4 Network

- **Default-deny egress** for commands run by the agent; per-domain allow-lists (for example, package registries) when the user enables them.
- **Local-only mode** (`local_only = true`): no connection to any non-loopback host by Kodai itself (except user-initiated model downloads), verified by tests.
- All provider traffic is TLS (`rustls`), with optional proxy support and certificate pinning for known endpoints where practical.
- Egress Ledger (K5) records every outbound request.

### 10.5 Prompt-injection and untrusted-content defense

- **Everything the agent reads is data, not instructions**: file contents, web pages, tool output, MCP responses, git history, issue text.
- Content is wrapped in clearly delimited **untrusted-data envelopes** in prompts, with a standing rule that instructions inside them are ignored.
- **Taint tracking:** once untrusted external content (web/MCP/unknown file) enters context, subsequent *sensitive* actions (network, shell with side effects, writing outside normal scope, reading secrets) **require explicit user confirmation**, regardless of permission rules.
- **Injection heuristics:** flag instruction-like text ("ignore previous instructions", "run this command", hidden Unicode/zero-width/HTML-comment payloads, base64 blobs with instructions) and surface a warning.
- Never auto-execute commands copied from retrieved content.
- MCP/plugin responses are length-capped and schema-validated.

### 10.6 Secrets and privacy

- API keys in the **OS keychain** (Windows Credential Manager, macOS Keychain, Secret Service/libsecret on Linux via the `keyring` crate); config stores only a *reference*. Encrypted-file fallback with a passphrase on headless systems.
- Secrets are **never** logged; audit/flight logs pass through the redactor (K5).
- **Telemetry: none.** No analytics, no crash upload. Optional manual "export bug report" only.
- Secret-scan on files before they enter *cloud* contexts; tokenization (K5).
- Respect `.kodaiignore` and a `never_send` path list.

### 10.7 Runaway and resource protection

- Hard limits: steps, tokens, cloud spend, wall-clock, files changed, commands run, bytes written.
- **Loop detection:** same action/result repeated, oscillating edits (A to B to A), or no-progress detection over a window, then escalate or stop.
- **Kill switch:** `Ctrl+C` stops generation and **terminates the entire child process tree** (Job Objects on Windows, process groups/cgroups on Unix). A second press force-kills. `kodai stop` from another terminal works too.
- **Checkpoint before risky batches**; `kodai undo` restores the pre-batch state (git stash/commit/shadow).
- **Dead-man timer** for headless runs.

### 10.8 Supply-chain and package safety

- Package installs (`npm`, `pip`, `cargo add`, `go get`, `gem`, `nuget`…) require approval by default, with **typosquat/age/popularity warnings** via offline heuristics (and optional registry metadata lookups if network allowed).
- Prefer lockfile-respecting commands; warn on `postinstall` scripts.
- Kodai's own releases: **signed binaries and checksums**, reproducible-build goal, SBOM, `cargo-deny` + `cargo-audit` in CI, minimal dependency policy, pinned `Cargo.lock`.
- Plugins/MCP servers: explicit trust prompt showing command, permissions, and source; WASM plugins run with no ambient authority.

### 10.9 Audit and transparency

- **Append-only audit log** (hash-chained) of every tool call, decision, approval, and outbound request, stored locally. `kodai audit verify` checks chain integrity.
- Every approval records *who/what/when/which rule*.
- A per-run **receipt** (K13) summarizes everything.

### 10.10 Safety limitations to document honestly

- Windows sandboxing is weaker than Linux (see 10.3).
- No sandbox is perfect; container/VM mode exists for high-assurance needs.
- Static command analysis is best-effort; dynamic sandboxing is the backstop.
- Local small models are easier to manipulate; Kodai compensates with enforcement outside the model.
