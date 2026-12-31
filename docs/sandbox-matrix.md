# Sandbox Enforcement Matrix (M02 Policy -> M06 OS Sandbox)

> Companion to `instructions/README/10_safety_security.md` §10.3 and `instructions/README/milestones/M06_sandbox_per_os.md`.
> M02 (`kodai-safety`) defines the policy decisions and process-tree kill switch; M06 (`kodai-sandbox`) will enforce OS-level confinement. **OS sandboxing is not yet implemented (`M06`).**

| Control | Today (M02–M05 Policy Layer) | Linux (M06 TODO) | macOS (M06 TODO) | Windows (M06 TODO) |
|---|---|---|---|---|
| **Filesystem write confinement** | `kodai-safety::paths::resolve` + `ProtectedPaths` + parent-symlink-checked `atomic_write` (built-in tools only) | Landlock ABI + bubblewrap bind-mounts | Seatbelt (`sandbox-exec`) `file-write*` rules | Restricted token / AppContainer ACLs (weaker; document gap) |
| **Protected paths deny** | `rules/protected_paths.toml` (`.git/`, `.kodai/`, `kodai.toml`, `~/.ssh`, `id_*`, `.env*`, shell rc, credential stores) | Landlock deny / unmounted | Seatbelt explicit `(deny file* ...)` | ACL deny / container mode recommended |
| **Network egress** | `cmdparse` classifies `network` -> `Ask` / `Deny` (policy helper; `shell` tool arrives in M06); providers disable redirects & enforce `local_only` | Network namespace (`--unshare-net`) | Seatbelt `(deny network*)` | Windows Firewall / AppContainer capability omission |
| **Process tree kill** | `kodai-sandbox::process_tree` (`process_group(0)` + `killpg`, Linux `PR_SET_PDEATHSIG` + `getppid` guard, Windows RAII Job Object) | `killpg` + cgroups v2 `cgroup.kill` | `killpg` | `CreateProcessW(CREATE_SUSPENDED)` + Job Object `KILL_ON_JOB_CLOSE` |
| **CPU / RAM / PID limits** | `kodai-safety::limits::Budget` (agent loop); `kodai-verify` timeouts & output caps | cgroups v2 / `setrlimit` | `setrlimit` | Job Object memory / process limits |
| **Environment scrubbing** | `kodai-verify` scrubs child env to allow-list (M06 generalizes to all sandboxed commands) | `env_clear()` + allow-list | `env_clear()` + allow-list | `env_clear()` + allow-list |
