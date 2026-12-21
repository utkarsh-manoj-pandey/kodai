//! Context budgeting, deterministic signatures-only repo map, compaction, and smart truncation.

#![forbid(unsafe_code)]

pub mod budget;
pub mod compact;
pub mod repo_map;

pub use budget::{trim_to_token_cap, BudgetEntry, ContextBudget, SectionKind};
pub use compact::{compact_deterministic, compact_with_model, smart_truncate};
pub use repo_map::{Focus, RankedFile, RepoMap};

#[cfg(test)]
mod tests {
    use super::*;
    use kodai_index::{index_workspace, IndexController, IndexStore, IndexerConfig};
    use kodai_providers::{estimate_tokens, Message};
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn repo_map_is_byte_deterministic_and_ranks_focus_first() {
        let tmp = TempDir::new().expect("tempdir");
        fs::create_dir_all(tmp.path().join("src")).expect("mkdir");
        fs::write(
            tmp.path().join("src/auth.rs"),
            "pub fn verify_token(tok: &str) -> bool { !tok.is_empty() }\n",
        )
        .expect("write auth");
        fs::write(
            tmp.path().join("src/math.rs"),
            "pub fn add_numbers(a: i32, b: i32) -> i32 { a + b }\n",
        )
        .expect("write math");
        fs::write(
            tmp.path().join("src/main.rs"),
            "use crate::auth::verify_token;\nfn main() { let _ = verify_token(\"x\"); }\n",
        )
        .expect("write main");

        let mut store = IndexStore::open_workspace(tmp.path()).expect("open");
        index_workspace(
            tmp.path(),
            &mut store,
            &IndexerConfig::default(),
            &IndexController::new(),
        )
        .expect("index");

        let focus = Focus {
            goal: "fix verify_token bug".into(),
            touched_files: vec!["src/auth.rs".into()],
            focus_files: vec![],
        };
        let m1 = RepoMap::render(&store, 256, &focus).expect("map 1");
        let m2 = RepoMap::render(&store, 256, &focus).expect("map 2");
        assert_eq!(m1, m2, "repo map must be byte-identical across runs");
        assert!(m1.contains("verify_token"));

        let ranked = RepoMap::rank_files(&store, &focus).expect("rank");
        assert_eq!(ranked[0].path, "src/auth.rs");
    }

    #[test]
    fn context_budget_enforces_caps_and_evicts_properly() {
        let mut budget = ContextBudget::new(1000, 300); // 700 usable
        budget.push(
            SectionKind::SystemPrompt,
            "sys",
            "System prompt.",
            None,
            false,
        );
        budget.push(
            SectionKind::ToolOutputs,
            "old_tool",
            &"x".repeat(4000),
            Some(200),
            true,
        );
        budget.push(
            SectionKind::Snippets,
            "code",
            &"fn a() {}\n".repeat(100),
            Some(500),
            true,
        );
        budget.push(
            SectionKind::RepoMap,
            "map",
            &"src/a.rs\n".repeat(200),
            Some(400),
            true,
        );
        assert!(
            budget.used_tokens() <= budget.usable_tokens(),
            "used {} > usable {}",
            budget.used_tokens(),
            budget.usable_tokens()
        );
        assert!(budget
            .entries
            .iter()
            .any(|e| e.kind == SectionKind::SystemPrompt));
        assert!(budget.xray_summary().contains("Context budget:"));
    }

    #[test]
    fn smart_truncate_preserves_head_tail_and_error_lines() {
        let mut lines = Vec::new();
        for i in 0..100 {
            if i == 50 {
                lines.push("error[E0308]: mismatched types here".to_string());
            } else {
                lines.push(format!("line {i} padding content for truncation test"));
            }
        }
        let big = lines.join("\n");
        let (trimmed, was_trunc) = smart_truncate(&big, 1200);
        assert!(was_trunc);
        assert!(trimmed.contains("line 0"));
        assert!(trimmed.contains("line 99"));
        assert!(trimmed.contains("error[E0308]"));
        assert!(trimmed.contains("lines omitted"));
    }

    #[test]
    fn deterministic_compaction_keeps_goal_and_plan_verbatim() {
        let msgs = vec![
            Message::tool_result("c1", "ok read 40 lines"),
            Message::tool_result("c2", "error: test_paginate failed"),
        ];
        let out = compact_deterministic(
            &msgs,
            "Fix paginate off-by-one",
            Some("1. Read 2. Fix"),
            200,
        );
        assert!(out.contains("GOAL: Fix paginate off-by-one"));
        assert!(out.contains("PLAN: 1. Read 2. Fix"));
        assert!(out.contains("[unresolved]"));
        assert!(estimate_tokens(&out).tokens <= 220);
    }
}
