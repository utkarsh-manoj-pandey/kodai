//! Core foundations for Kodai: paths, configuration, logging, prompts, sessions, and agent loop.

#![forbid(unsafe_code)]

pub mod agent;
pub mod config;
pub mod logging;
pub mod paths;
pub mod planner;
pub mod prompt;
pub mod scaffold;
pub mod session;

pub use agent::{
    AgentConfig, AgentError, AgentLoop, AgentOutcome, ApprovalDecision, ApprovalHandler,
    AutoApproveHandler, DenyAllHandler, TerminalApprovalHandler,
};
pub use config::{CliOverrides, Config, ConfigError, EnvOverrides, Mode};
pub use logging::{init_logging, LogConfig, LogFormat, LoggingError, LoggingGuard};
pub use paths::{PathEnvOverrides, PathError, PathOpts, Paths};
pub use planner::{
    build_planner_prompt, build_self_repair_prompt, build_step_prompt, generate_plan, parse_plan,
    plan_json_schema, EscalationSignal, Plan, PlanStep, MAX_PLAN_STEPS,
};
pub use prompt::{build_stable_system_prompt, wrap_untrusted_data, PromptBuilder, PromptParts};
pub use scaffold::{
    policy_for, sanitize_model_output, EditFormat, ModelFamily, ModelProfileFile, ProfileError,
    SanitizedOutput, ScaffoldPolicy, VerifyCadence, MAX_FEWSHOT_TOKENS,
};
pub use session::{SessionRecord, SessionStore};
