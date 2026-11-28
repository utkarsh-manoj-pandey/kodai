//! Core foundations for Kodai: paths, configuration, logging, prompts, sessions, and agent loop.

#![forbid(unsafe_code)]

pub mod agent;
pub mod config;
pub mod logging;
pub mod paths;
pub mod prompt;
pub mod session;

pub use agent::{
    AgentConfig, AgentError, AgentLoop, AgentOutcome, ApprovalDecision, ApprovalHandler,
    AutoApproveHandler, DenyAllHandler, TerminalApprovalHandler,
};
pub use config::{CliOverrides, Config, ConfigError, EnvOverrides, Mode};
pub use logging::{init_logging, LogConfig, LogFormat, LoggingError, LoggingGuard};
pub use paths::{PathEnvOverrides, PathError, PathOpts, Paths};
pub use prompt::{build_stable_system_prompt, wrap_untrusted_data};
pub use session::{SessionRecord, SessionStore};
