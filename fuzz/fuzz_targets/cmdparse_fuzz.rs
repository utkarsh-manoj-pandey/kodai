#![no_main]

use kodai_safety::{parse_and_classify, CommandKnowledgeBase, Shell};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let kb = CommandKnowledgeBase::load_default();
        for shell in [Shell::Bash, Shell::PowerShell, Shell::Cmd] {
            let _ = parse_and_classify(s, shell, &kb);
        }
    }
});
