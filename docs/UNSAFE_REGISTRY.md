# Unsafe Code Registry

Every crate in the Kodai workspace enforces `#![forbid(unsafe_code)]` by default.
Only crates explicitly listed below may use `#![deny(unsafe_code)]` with isolated, audited `unsafe` blocks accompanied by `// SAFETY:` comments and dedicated tests.

| Crate | Module | Justification | Status |
|---|---|---|---|
| `kodai-sandbox` | *(planned M06)* | OS sandbox syscalls (Landlock/seccomp, Seatbelt, Windows Job Objects/restricted tokens) | Placeholder (no `unsafe` yet) |
| `kodai-engine` | *(planned M03/M05)* | Optional process/memory FFI if needed | Placeholder (no `unsafe` yet) |
