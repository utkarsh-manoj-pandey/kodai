# Unsafe Code Registry

Every crate in the Kodai workspace enforces `#![forbid(unsafe_code)]` by default.
Only crates explicitly listed below may use `#![deny(unsafe_code)]` with isolated, audited `unsafe` blocks accompanied by `// SAFETY:` comments and dedicated tests.

| Crate | Module | Justification | Status |
|---|---|---|---|
| `kodai-sandbox` | `process_tree` | Unix `killpg`/`kill`, Linux `prctl(PR_SET_PDEATHSIG, SIGTERM)` in `pre_exec`, and Windows Job Objects (`CreateJobObjectW`, `SetInformationJobObject`, `AssignProcessToJobObject`, `TerminateJobObject`, `CloseHandle`) for process-tree kill switch | Active (`M02`, audited with `// SAFETY:` comments & tests) |
| `kodai-engine` | *(planned M03/M05)* | Optional process/memory FFI if needed | Placeholder (no `unsafe` yet) |
