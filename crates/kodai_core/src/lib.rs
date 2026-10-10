pub mod diff;
pub mod ffi;
pub mod indexer;
pub mod sandbox;
pub mod searcher;
pub mod tokens;

pub use diff::{apply_surgical_edit, generate_unified_diff, EditResult, UnifiedDiffResult};
pub use ffi::*;
pub use indexer::{index_workspace, render_tree, FileEntry, IndexOptions, WorkspaceIndex};
pub use sandbox::{classify_command_risk, run_sandboxed_command, CommandOutput, RiskLevel};
pub use searcher::{find_files, search_code, SearchMatch, SearchResult};
pub use tokens::{check_context_budget, count_tokens, ContextBudget};

pub fn version() -> &'static str {
    "kodai_core 0.1.0"
}
