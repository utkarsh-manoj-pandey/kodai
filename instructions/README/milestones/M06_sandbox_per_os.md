# M06 — OS-level sandbox, network control, resource limits

**Goal:** enforce the policy decisions from M02 at the **operating-system level**, on all three OSes, with *honest capability reporting*. This is the hardest cross-platform milestone.

**Read first:** `10_safety_security.md` §10.3–10.4, `docs/THREAT_MODEL.md`, `11_cross_platform.md`.

## Deliverables
1. **`Sandbox` trait** (`kodai-sandbox`) + `SandboxPolicy`:
   ```rust
   pub struct SandboxPolicy {
       pub fs_read: Vec<PathRule>, pub fs_write: Vec<PathRule>, pub fs_deny: Vec<PathRule>,
       pub network: NetPolicy /*Deny|Allowlist(hosts)|Loopback*/,
       pub limits: Limits /*cpu_time, wall, mem, procs, output_cap*/,
       pub env: EnvPolicy /*allowlist, scrubbed*/, pub cwd: PathBuf, pub fake_home: Option<PathBuf>,
   }
   pub struct SandboxCapabilities { pub fs_confinement: Level, pub network_block: Level, pub mem_limit: Level, pub proc_limit: Level, pub kill_tree: Level, pub notes: Vec<String> }
   pub enum Level { Full, Partial, None }
   ```
2. **Linux:** Landlock (filesystem; feature-detect ABI version) + seccomp-bpf (deny dangerous syscalls; network via seccomp or net namespace when unprivileged user namespaces are available) + **bubblewrap** integration when installed (preferred for stronger isolation) + cgroup v2 limits when delegated, else `setrlimit`. Degrade gracefully with capability report.
3. **macOS:** Seatbelt profiles generated from `SandboxPolicy` (`sandbox-exec`, deprecated but functional — isolate behind the trait so it can be swapped) + `setrlimit`; process groups for kill.
4. **Windows:** restricted token / low-integrity or **AppContainer** where feasible, **Job Object** for kill-on-close, memory and process limits, UI restrictions; filesystem confinement is *weaker* — implement what's feasible (e.g. restricted SIDs/ACL-based approaches) and **report `Partial` honestly**. Provide the **container mode** (below) as the high-assurance option.
5. **Container mode (optional, all OS):** detect Docker/Podman; run commands in an ephemeral container with workspace bind-mount (read-write only for the shadow workspace when K7 exists), no network by default, resource limits. Treat as a separate `Sandbox` impl.
6. **Network policy:** default deny for executed commands. Allow-list mode for package registries (domain-based proxy or DNS-level filtering is complex; start with: namespace/network blocking + a tiny **local allow-list HTTP(S) proxy** that Kodai starts and injects via env for commands that opt in; record in Egress Ledger). Document limitations.
7. **Environment scrubbing:** allow-list env vars (PATH, LANG, TERM, TMP*, a few build toolchain vars); never inherit tokens/secrets; fake `HOME` option (also used by K26 later).
8. **Output + time limits:** stream output with caps; timeouts that kill the tree; truncation markers.
9. **Integration into tools:** `shell`, `run_tests`, `build`, plugins and hooks run via `Sandbox`; if `sandbox.require = "strict"` and capabilities are insufficient → refuse with explanation; `"best_available"` → run with warning banner and audit event.
10. **`kodai doctor --sandbox`:** prints capability matrix for this machine + how to improve (install bubblewrap, enable user namespaces, install Docker, etc.).
11. `docs/sandbox-matrix.md`: authoritative table of what is enforced per OS/version.

## Tests (adversarial; run per OS in CI)
- Read/write outside allowed roots fails; writes inside succeed; symlink/junction escape attempts fail.
- Network connect attempts fail under `Deny` (loopback behavior as specified).
- Fork bomb / memory hog contained by limits (use bounded test programs; run in CI with care).
- Env scrubbing: secrets in parent env invisible to child.
- Kill tree on timeout, on Ctrl+C, and on parent crash (Job Object kill-on-close; Unix: `PR_SET_PDEATHSIG` where available).
- Capability report matches observed behavior (self-test: `kodai doctor --sandbox --verify` actually attempts forbidden operations and confirms they're blocked).

## Definition of Done
- [ ] Escape suite passes on all OSes within the documented guarantees.
- [ ] Capability reports are truthful (self-test).
- [ ] `docs/sandbox-matrix.md` complete; gaps called out in README FAQ.
- [ ] ADR for: Windows approach, Seatbelt-deprecation plan, proxy design.

## Pitfalls
- Landlock availability varies by kernel; seccomp rules that are too strict break compilers/package managers (maintain per-tool profiles; test with cargo/npm/pip/go).
- AppContainer breaks many dev tools; offer profiles (`strict`, `dev`) and be honest.
- Never claim "sandboxed" in UI when the level is `None`/`Partial` without saying so.

## Out of scope
Blast-radius dry-run (M07/M08), honeytokens (M13).
