# 5. Model provider layer

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

### 5.1 Supported provider types

| Type | Covers | Notes |
|---|---|---|
| **OpenAI-compatible** | Ollama, LM Studio, llama.cpp server, vLLM, OpenRouter, Groq, Together, DeepSeek, Mistral API, many others | The workhorse. One implementation, huge coverage. Configure `base_url`, `api_key_ref`, `model`. |
| **Anthropic native** | Claude models | Native tool-use and streaming semantics. |
| **Gemini native** | Google models | Native tool-use and streaming semantics. |
| **Local engine (managed)** | GGUF models via the Kodai-managed llama.cpp sidecar | Full control: grammar, KV snapshots, backend failover. |

### 5.2 Capability profile (TOML)

```toml
[model."qwen-coder-7b-q4"]
provider        = "local"
context_window  = 16384          # effective, from Model Exam (not just advertised)
supports_native_tools = false
supports_grammar      = true
edit_format     = "structural"   # structural | search_replace | udiff | whole_file
scaffold_dial   = 4
max_step_tokens = 1200
prompt_family   = "qwen"
cost_per_mtok_in  = 0.0
cost_per_mtok_out = 0.0
quality_tier    = "small"        # small | medium | large | frontier
privacy         = "local"        # local | cloud
```

### 5.3 Robustness features

- Streaming with partial-output handling; cancellation propagates to the engine.
- Retry with exponential backoff and jitter; honors `Retry-After`.
- Rate-limit and quota awareness per provider.
- Fallback chains: `primary → secondary → local`.
- Token counting via the provider's tokenizer when available, otherwise a conservative estimator (clearly flagged as approximate).
- Cost accounting per request/session/day with hard caps.

### 5.4 Routing and escalation

```toml
[routing]
default      = "local-small"
escalate_to  = ["local-large", "cloud-strong"]   # tried in order, subject to policy
escalate_on  = ["verify_fail>=3", "loop_detected", "low_confidence", "context_overflow"]
max_cloud_spend_per_task = 0.25
local_only   = false                              # true = never contact cloud
```

Routing decisions are logged with reasons. See **K6** for the minimal-handoff brief format.
