# 4. Architecture

> Part of the Kodai spec. Section numbers in this folder match file-number prefixes (e.g. "Section 10.2" = `10_safety_security.md`).

### 4.1 High-level diagram

```text
┌──────────────────────────────────────────────────────────────────────┐
│ FRONTENDS                                                            │
│  CLI · TUI (ratatui) · Headless/JSON · Editor bridge (LSP/ACP, later)│
├──────────────────────────────────────────────────────────────────────┤
│ KODAI CORE (Rust)                                                    │
│  Agent Loop · Planner · Run Contract · Scaffold Dial                 │
│  Context Manager (budgeter, compactor, X-ray)                        │
│  Edit Compiler (tree-sitter + LSP) · Verifier (tiered)               │
│  Tool Runtime · Permission Engine · Blast-Radius Analyzer            │
│  Sandbox (per-OS) · Shadow Workspace · Checkpoints (git)             │
│  RAM Governor · Power/Thermal Policy · Egress Ledger · Redactor      │
│  Repo Indexer (SQLite) · Lesson Ledger · Docs Index · Flight Recorder│
├──────────────────────────────────────────────────────────────────────┤
│ PROVIDER LAYER                                                       │
│  trait LlmProvider                                                   │
│   ├─ OpenAI-compatible HTTP (covers most local servers + clouds)     │
│   ├─ Anthropic native · Gemini native                                │
│   └─ Local engine adapter ──► Engine Supervisor ──► llama.cpp sidecar│
│                                   (backend: CUDA/HIP/Vulkan/Metal/   │
│                                    SYCL/CPU/…  with hot failover)    │
├──────────────────────────────────────────────────────────────────────┤
│ EXTENSIONS (all out-of-process or sandboxed)                         │
│  MCP servers · Python plugins (JSON-RPC/MCP) · WASM plugins · Hooks  │
└──────────────────────────────────────────────────────────────────────┘
```

### 4.2 Process model

- **`kodai` (main process, Rust):** everything in the core. Single static-ish binary.
- **`kodai-engine` (sidecar):** a managed llama.cpp server/process per active local model. *Why a sidecar first:* crash isolation, trivial full unload (K9), easy backend swapping and hot failover (K10), no C++ build complexity inside the main binary. An *embedded* in-process mode via Rust bindings MAY be added later behind a cargo feature for users who want a single process.
- **Plugins:** each Python/MCP plugin is its own child process, spawned lazily, killed when idle.
- **Sandboxed command runners:** every shell command executes in a child under the OS sandbox (Section 10.3).

### 4.3 The agent loop (pseudo-code)

```text
loop (until success | budget exhausted | user abort):
    governor.tick()                      # K1: adapt to memory pressure
    state   = context.build(goal, plan, lessons, repo_map, history)   # budgeted
    reply   = provider.complete(state, grammar=tool_grammar_if_needed)
    actions = parse_and_validate(reply)                                 # schema/grammar checked
    for a in actions:
        decision = permissions.decide(a)                                # allow/ask/deny
        if decision == ask:   decision = ui.confirm(a, blast_radius(a)) # K11
        if decision == deny:  observe("denied: " + reason); continue
        checkpoint_if_risky(a)
        result = tools.execute(a, sandbox, limits)
        recorder.log(a, result)                                         # K8, audit
        observe(truncate_smart(result))
    verification = verifier.run_tiered(changes)                         # K17
    if verification.failed:
        scaffold.maybe_raise(); attempts += 1
        if stuck(attempts, loop_detector): escalate_with_brief()        # K6
    else:
        plan.advance()
final: receipt(goal, changes, evidence, budgets)                        # K13
```

### 4.4 Key traits (Rust sketches; adapt as needed)

```rust
#[async_trait::async_trait]
pub trait LlmProvider: Send + Sync {
    fn id(&self) -> &str;
    fn capabilities(&self) -> &CapabilityProfile;
    async fn complete(&self, req: CompletionRequest) -> Result<CompletionStream, ProviderError>;
    async fn count_tokens(&self, text: &str) -> Result<usize, ProviderError>;
    async fn health(&self) -> HealthStatus;
}

pub struct CompletionRequest {
    pub messages: Vec<Message>,
    pub tools: Option<Vec<ToolSpec>>,
    pub grammar: Option<Grammar>,        // GBNF / JSON-schema constraint when supported
    pub max_tokens: u32,
    pub temperature: f32,
    pub seed: Option<u64>,
    pub stop: Vec<String>,
    pub cache_key: Option<String>,       // for prefix/KV reuse (K9)
}

pub trait Sandbox: Send + Sync {
    fn capability_report(&self) -> SandboxCapabilities;   // honest: what is/isn't enforced
    fn spawn(&self, cmd: &CommandSpec, policy: &SandboxPolicy) -> Result<ChildHandle, SandboxError>;
}

#[async_trait::async_trait]
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;                            // name, JSON schema, risk class
    fn risk(&self, args: &serde_json::Value) -> RiskClass; // used by permissions + blast radius
    async fn run(&self, ctx: &ToolContext, args: serde_json::Value) -> Result<ToolOutput, ToolError>;
}

pub trait MemorySource: Send + Sync {                      // injectable for tests (K1)
    fn snapshot(&self) -> MemSnapshot;                     // rss_agent, rss_engine, sys_free
}

pub trait EngineBackend: Send + Sync {
    fn kind(&self) -> BackendKind;                         // Cuda, Hip, Vulkan, Metal, Sycl, Cpu, ...
    fn detect(&self) -> Vec<DeviceInfo>;
    fn launch(&self, model: &ModelSpec, params: &EngineParams) -> Result<EngineHandle, EngineError>;
}
```
