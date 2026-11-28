# 14. Configuration

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

Precedence (low to high): built-in defaults → global config → project config (`kodai.toml` in repo) → `KODAI.md` directives → environment variables → CLI flags. Project config **cannot loosen** global safety settings (it can only tighten them) unless the user explicitly approves.

### 14.1 Example `kodai.toml`

```toml
[general]
mode = "ask"                  # plan | ask | auto
local_only = false
telemetry = "off"             # fixed: off (no telemetry exists); reserved for future opt-in
portable = false

[budget]
ram_mb = "auto"               # "auto" or an integer
max_steps = 60
max_minutes = 30
max_tokens = 400_000
max_cloud_usd = 0.50
max_files_changed = 25

[engine]
mode = "managed"              # managed | external
backend_preference = "auto"   # auto | ["cuda","vulkan","cpu"]
gpu_layers = "auto"
context_size = "auto"
kv_cache_type = "auto"        # auto | f16 | q8_0 | q4_0
idle_unload_minutes = 10
snapshot_prefix_cache = true

[providers.local]
type = "local-engine"
model = "qwen-coder-7b-q4"

[providers.cloud-strong]
type = "openai-compatible"
base_url = "https://api.example.com/v1"
api_key_ref = "keychain:kodai/cloud-strong"
model = "your-model-name"
preview_before_send = true

[routing]
default = "local"
escalate_to = ["cloud-strong"]
escalate_on = ["verify_fail>=3", "loop_detected"]
max_cloud_spend_per_task = 0.25

[privacy]
redact_mode = "tokenize"      # tokenize | block | off
never_send = ["**/.env*", "**/secrets/**", "**/*.pem"]

[sandbox]
require = "best_available"    # best_available | strict (fail if weak) | container
network = "deny"              # deny | allowlist
network_allowlist = ["crates.io", "static.crates.io", "registry.npmjs.org", "pypi.org"]
command_timeout_s = 120
command_memory_mb = 2048
output_cap_kb = 256

[verify]
mode = "tiered"
commands = { rust = "cargo check", python = "ruff check .", js = "tsc --noEmit" }
test_command = "auto"

[shadow_workspace]
enabled = true
strategy = "auto"             # auto | worktree | reflink | hardlink | copy
exclude = ["target", "node_modules", ".venv"]

[ui]
theme = "auto"
plain = false
```

### 14.2 `KODAI.md` (project instructions)

Free-form Markdown the agent reads at session start (also supports `AGENTS.md`). Recommended sections: build/test commands, code style, architecture notes, "never do" rules, and verification preferences. Size-capped in context (Section 8.1). Content from `KODAI.md` is **trusted only if the file is part of the user's own repo and unmodified since first approval**; changes trigger a diff prompt (protects against hostile repos).
