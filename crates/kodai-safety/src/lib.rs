//! Kodai safety core: path confinement, permission engine, structural command parser,
//! resource limits, kill switch, and secret redaction.

#![forbid(unsafe_code)]

pub mod cmdparse;
pub mod limits;
pub mod paths;
pub mod permissions;
pub mod redact;

pub use cmdparse::{
    classify_command, parse_and_classify, parse_command, CommandClassification, CommandConstructs,
    CommandKnowledgeBase, ParseConfidence, ParsedCommand, Shell, SimpleCommand,
};
pub use limits::{Budget, BudgetExceeded, BudgetUsage, KillSwitch, LoopDetector};
pub use paths::{
    atomic_write, atomic_write_in, open_verified_read, resolve, Access, FileFingerprint,
    PathDenied, ProtectedPaths, SafePath, Workspace,
};
pub use permissions::{
    decide, load_project_approvals, save_project_approval, ActionRequest, AutonomyMode, Decision,
    PermissionError, PermissionRule, PolicyCtx, RuleDecision, RuleScope, RuleSet, SensitiveClass,
    TaintState,
};
pub use redact::{redact_secrets, REDACTED_MARKER};
