# Unsafe Code Registry

Every crate in the Kodai workspace enforces `#![forbid(unsafe_code)]` by default.
Only crates explicitly listed below may use `#![deny(unsafe_code)]` with isolated, audited `unsafe` blocks accompanied by `// SAFETY:` comments and dedicated tests.

| Crate | Module | Justification | Status |
|---|---|---|---|
| `kodai-sandbox` | `process_tree` | Unix `killpg`/`kill`, Linux `prctl(PR_SET_PDEATHSIG, SIGTERM)` + `getpid`/`getppid` race guard in `pre_exec`, and Windows Job Objects (`CreateJobObjectW`, `std::mem::zeroed`, `SetInformationJobObject`, `AssignProcessToJobObject`, `TerminateJobObject`, `CloseHandle` via RAII `JobHandle`) for process-tree kill switch (`libc::kill` is test-only) | Active (`M02`, audited with `// SAFETY:` comments & tests) |
