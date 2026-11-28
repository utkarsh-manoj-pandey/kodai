# Manual Test Procedures and Results

> For things CI can't cover (real GPUs, OS-specific sandboxes, installers, performance). The AI builder must add a procedure here for every "NEEDS HUMAN TEST" item and humans record results.

## How to record a result
Copy the template, fill it, append under "Results".

```
### [Test ID] — [short name]
- Date / tester:
- Kodai version / commit:
- Machine: CPU / RAM / GPU / driver / OS version
- Engine version & backend:
- Model & quant:
- Steps followed:
- Expected:
- Actual:
- Metrics (tok/s, RAM, time):
- Status: PASS / FAIL / PARTIAL
- Notes / logs attached:
```

## Procedures

### MT-001 — Offline local run (M03)
1. Fresh machine/user profile; disconnect network after downloading model.
2. `kodai engine install cpu` (and `vulkan` where applicable), `kodai models pull <repo>:Q4_K_M`.
3. In a fixture repo: `kodai run "Rename function foo to bar across the project and update tests" --provider local`.
4. Verify: task completes; no network traffic (use OS firewall/monitor); engine process exits when Kodai exits.

### MT-002 — GPU acceleration per vendor (M03/M10)
For each GPU: `kodai doctor --gpu`, `kodai tune`, run a 512-token prompt benchmark, record backend + tok/s + VRAM. Then force each alternative backend (`kodai engine use <backend>`) and compare. Unplug/disable driver (or use fault injection) to test failover.

### MT-003 — Failover (M10)
During generation, kill the engine process (`kill -9` / Task Manager). Expect: notice → relaunch on next backend → request replayed → session continues.

### MT-004 — Hibernate/restore (M05)
Load 7B Q4 with a 6k-token prefix. Measure first-turn latency. Idle past `idle_unload_minutes`; confirm engine process gone and RAM freed. Send a new prompt; measure reload + restore time vs. no-snapshot baseline.

### MT-005 — Memory budget on an 8 GB machine (M05/M13)
Configure 7B Q4, ctx 8k. Run agent while building a medium project (Rust or TypeScript). Record peak system memory, swap usage, whether OOM/Arbiter yield occurred.

### MT-006 — Sandbox self-test (M06)
Run `kodai doctor --sandbox --verify` on each OS. Attempt manual escapes: write to `~/`, read `~/.ssh`, open network socket, spawn 1000 processes, allocate 8 GB. Expect blocked/limited per capability report.

### MT-007 — Installers (M12)
On clean VMs: Windows 10/11, macOS (Intel + Apple Silicon if available), Ubuntu LTS, Fedora, Arch. Install via each channel; run `kodai --version`, `kodai doctor`.

### MT-008 — Terminal matrix (M07)
Windows Terminal, legacy console, PowerShell ISE-less console, macOS Terminal, iTerm2, GNOME Terminal, Konsole, tmux, SSH session. Check rendering, resize, Ctrl+C, paste, color, Unicode.

### MT-009 — LAN Mesh (M13)
Two machines, mutual auth, run model across both; kill remote node mid-run → failover to local; attempt unauthenticated connect → rejected.

### MT-010 — Portable mode (M12)
Copy folder to USB; run on a second machine of same OS; use process monitor to verify no writes outside the folder (except OS temp / chosen workspace).

## Results
_(append below)_
