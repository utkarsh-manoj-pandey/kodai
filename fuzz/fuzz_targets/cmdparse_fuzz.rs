#![no_main]

use std::sync::OnceLock;

use kodai_safety::{
    classify_command, parse_command, CommandKnowledgeBase, Decision, ParseConfidence,
    SensitiveClass, Shell,
};
use libfuzzer_sys::fuzz_target;

static KB: OnceLock<CommandKnowledgeBase> = OnceLock::new();

fuzz_target!(|data: &[u8]| {
    let kb = KB.get_or_init(CommandKnowledgeBase::load_default);
    if let Ok(s) = std::str::from_utf8(data) {
        for shell in [
            Shell::Bash,
            Shell::Sh,
            Shell::Zsh,
            Shell::PowerShell,
            Shell::Cmd,
        ] {
            let parsed = parse_command(s, shell);
            let cls = classify_command(&parsed, kb);

            // Invariant 1: low-confidence or empty parses must never be Allow.
            if parsed.confidence == ParseConfidence::Low || parsed.simple.is_empty() {
                assert!(
                    !matches!(cls.decision, Decision::Allow),
                    "low-confidence/empty parse allowed for shell={shell:?} input={s:?}"
                );
            }

            // Invariant 2: Allow decisions must carry no side-effect sensitivity,
            // no eval/subst/subshell/heredoc constructs, and no inline env overrides.
            if cls.decision == Decision::Allow {
                assert_eq!(cls.sensitive, SensitiveClass::None);
                assert!(!parsed.constructs.eval_like);
                assert!(!parsed.constructs.subst);
                assert!(!parsed.constructs.subshell);
                assert!(!parsed.constructs.heredoc);
                assert!(parsed.simple.iter().all(|c| c.env.is_empty()));
            }
        }
    }
});
