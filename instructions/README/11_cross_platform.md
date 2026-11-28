# 11. Cross-platform strategy

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

### 11.1 Support matrix (targets)

| OS | Architectures | Tier |
|---|---|---|
| Linux (glibc + musl) | x86_64, aarch64 | Tier 1 |
| macOS 12+ | x86_64, aarch64 (Apple Silicon) | Tier 1 |
| Windows 10/11 | x86_64, aarch64 | Tier 1 (x86_64), Tier 2 (aarch64) |
| FreeBSD and others | x86_64 | Community / best-effort |

### 11.2 Known cross-platform pitfalls (must be handled)

- **Shells:** detect bash/zsh/fish/PowerShell/cmd; tell the model which shell and OS it is on; provide command-translation hints; prefer **argv-based execution without a shell** whenever possible (avoids quoting bugs).
- **Paths:** `\` vs `/`, drive letters, UNC paths, `\\?\` long paths, reserved names (`CON`, `NUL`), trailing dots/spaces; case sensitivity; Unicode normalization (NFC/NFD on macOS).
- **Line endings and encodings:** preserve CRLF/LF per file; detect BOM and non-UTF-8 encodings; never "normalize" silently.
- **File locking and permissions:** Windows locks open files; handle `ERROR_SHARING_VIOLATION` with retry; preserve exec bits on Unix.
- **Process management:** process groups vs Job Objects; signals vs `GenerateConsoleCtrlEvent`.
- **PTY:** use a cross-platform PTY crate (e.g., `portable-pty`); ConPTY on Windows.
- **Terminal UI:** `crossterm` + `ratatui`; degrade gracefully on limited terminals; support `NO_COLOR`.
- **Home/config/data dirs:** use the `directories`/`dirs` crates (XDG on Linux, Library on macOS, AppData on Windows) unless Portable Mode (K16).
- **Time, locale, and encoding of subprocess output.**

### 11.3 Packaging and distribution

- Single binary per platform (static where feasible; `rustls` rather than OpenSSL to avoid system dependencies).
- Tooling: `cargo-dist` or equivalent for archives and installers.
- Channels: GitHub Releases, `curl | sh` / PowerShell installer (with checksum verification and a "read the script first" note), Homebrew, Scoop, winget, AUR, Nix, `cargo install`, `.deb`/`.rpm`.
- Engine backends are **separate downloads** (`kodai engine install`) so the base binary stays small.
- Self-update (`kodai update`) with signature verification, opt-in only.

### 11.4 CI matrix

Linux (x86_64 + ARM64), macOS (Intel + Apple Silicon), Windows (x86_64). Every PR runs: build, clippy, fmt, unit tests, integration tests with **real commands**, path/line-ending fixtures, and the sandbox test-suite for each OS.
