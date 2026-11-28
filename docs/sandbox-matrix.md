# Sandbox Enforcement Matrix (M02 Policy -> M06 OS Sandbox)

> Companion to `instructions/README/10_safety_security.md` §10.3 and `instructions/README/milestones/M06_sandbox_per_os.md`.
> M02 (`kodai-safety`) defines the policy decisions and process-tree kill switch; M06 (`kodai-sandbox`) enforces OS-level confinement.

| Control | M02 (Policy Brain) | Linux (M06) | macOS (M06) | Windows (M06) |
|---|---|---|---|---|
| **Filesystem write confinement** | `kodai-safety::paths::resolve` + `ProtectedPaths` | Landlock ABI + bubblewrap bind-mounts | Seatbelt (`sandbox-exec`) `file-write*` rules | Restricted token / AppContainer ACLs (weaker; document gap) |
| **Protected paths deny** | `rules/protected_paths.toml` (`.git/`, `~/.ssh`, `.env*`, etc.) | Landlock deny / unmounted | Seatbelt explicit `(deny file* ...)` | ACL deny / container mode recommended |
| **Network egress** | `cmdparse` classifies `network` -> `Ask` / `Deny` | Network namespace (`--unshare-net`) | Seatbelt `(deny network*)` | Windows Firewall / AppContainer capability omission |
| **Process tree kill** | `kodai-sandbox::process_tree` (`process_group(0)` + `killpg`) | `killpg` + cgroups v2 `cgroup.kill` | `killpg` | Job Object `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` + `TerminateJobObject` |
| **CPU / RAM / PID limits** | `kodai-safety::limits::Budget` | cgroups v2 / `setrlimit` | `setrlimit` | Job Object memory / process limits |
| **Environment scrubbing** | Allow-listed env vars only (M06) | `env_clear()` + allow-list | `env_clear()` + allow-list | `env_clear()` + allow-list |
