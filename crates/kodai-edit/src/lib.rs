//! K4 Structural Edit Compiler: intent DSL, fuzzy symbol anchoring, indentation re-basing,
//! CRLF/LF preservation, tree-sitter pre-flight syntax verification, and unified diff hunks.

#![forbid(unsafe_code)]

pub mod compiler;
pub mod error;
pub mod intent;
pub mod whitespace;

pub use compiler::{
    apply, compile, verify_no_new_syntax_errors, CompiledEdit, Hunk, MAX_PARSE_BYTES,
};
pub use error::{EditError, SymbolCandidate};
pub use intent::{edit_intent_json_schema, EditIntent};
pub use whitespace::{
    detect_indent_unit, detect_line_ending, leading_indent, rebase_indent, LineEnding, MatchKind,
};

#[cfg(test)]
mod tests {
    use super::*;
    use kodai_safety::Workspace;
    use proptest::prelude::*;
    use std::fs;
    use tempfile::TempDir;

    fn test_ws(tmp: &TempDir) -> Workspace {
        Workspace::new(tmp.path().to_path_buf()).expect("workspace")
    }

    #[test]
    fn rust_replace_body_insert_delete_and_syntax_rejection() {
        let tmp = TempDir::new().expect("tempdir");
        let file = tmp.path().join("lib.rs");
        fs::write(
            &file,
            "/// Adds two ints\npub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
        )
        .expect("write");
        let ws = test_ws(&tmp);

        // Replace body
        let edited = compile(
            &EditIntent::ReplaceSymbolBody {
                file: "lib.rs".into(),
                symbol: "add".into(),
                new_body: "let sum = a + b;\nsum".into(),
            },
            &ws,
            None,
        )
        .expect("compile replace");
        assert!(edited.new_content.contains("/// Adds two ints"));
        assert!(edited.new_content.contains("    let sum = a + b;\n    sum"));
        assert!(!edited.hunks.is_empty());

        // Reject newly introduced syntax error
        let err = compile(
            &EditIntent::ReplaceSymbolBody {
                file: "lib.rs".into(),
                symbol: "add".into(),
                new_body: "let broken = ((".into(),
            },
            &ws,
            None,
        )
        .expect_err("must reject syntax error");
        assert!(matches!(err, EditError::IntroducedSyntaxError { .. }));

        // Insert after
        let after = compile(
            &EditIntent::InsertAfterSymbol {
                file: "lib.rs".into(),
                symbol: "add".into(),
                code: "pub fn sub(a: i32, b: i32) -> i32 { a - b }".into(),
            },
            &ws,
            None,
        )
        .expect("insert after");
        assert!(after.new_content.contains("pub fn sub"));

        // Delete includes doc comment
        let deleted = compile(
            &EditIntent::DeleteSymbol {
                file: "lib.rs".into(),
                symbol: "add".into(),
            },
            &ws,
            None,
        )
        .expect("delete");
        assert!(!deleted.new_content.contains("Adds two ints"));
        assert!(!deleted.new_content.contains("fn add"));
    }

    #[test]
    fn python_indentation_and_crlf_preserved() {
        let tmp = TempDir::new().expect("tempdir");
        let file = tmp.path().join("app.py");
        fs::write(
            &file,
            "class Calc:\r\n    def add(self, a, b):\r\n        return a + b\r\n",
        )
        .expect("write");
        let ws = test_ws(&tmp);

        let edited = compile(
            &EditIntent::ReplaceSymbolBody {
                file: "app.py".into(),
                symbol: "Calc::add".into(),
                new_body: "result = a + b\nreturn result".into(),
            },
            &ws,
            None,
        )
        .expect("python edit");
        assert!(edited.new_content.contains("\r\n"));
        assert!(edited.new_content.contains(
            "    def add(self, a, b):\r\n        result = a + b\r\n        return result\r\n"
        ));
    }

    #[test]
    fn fuzzy_suggestions_and_ambiguous_symbol_errors() {
        let tmp = TempDir::new().expect("tempdir");
        let file = tmp.path().join("dup.rs");
        fs::write(
            &file,
            "struct A;\nimpl A { fn run(&self) {} }\nstruct B;\nimpl B { fn run(&self) {} }\nfn parse_config() {}\n",
        )
        .expect("write");
        let ws = test_ws(&tmp);

        let amb = compile(
            &EditIntent::ReplaceSymbolBody {
                file: "dup.rs".into(),
                symbol: "run".into(),
                new_body: "()".into(),
            },
            &ws,
            None,
        )
        .expect_err("ambiguous");
        assert!(matches!(amb, EditError::AmbiguousSymbol { .. }));
        assert!(amb.to_string().contains("A::run"));
        assert!(amb.to_string().contains("B::run"));

        let missing = compile(
            &EditIntent::ReplaceSymbolBody {
                file: "dup.rs".into(),
                symbol: "parse_confg".into(),
                new_body: "()".into(),
            },
            &ws,
            None,
        )
        .expect_err("fuzzy missing");
        assert!(matches!(missing, EditError::SymbolNotFound { .. }));
        assert!(missing.to_string().contains("parse_config"));
    }

    #[test]
    fn fallback_search_replace_tabs_and_normalized_ws() {
        let tmp = TempDir::new().expect("tempdir");
        let file = tmp.path().join("notes.txt");
        fs::write(&file, "\talpha   beta\n\tgamma\n").expect("write");
        let ws = test_ws(&tmp);

        let edited = compile(
            &EditIntent::SearchReplace {
                file: "notes.txt".into(),
                search: "alpha beta\ngamma".into(),
                replace: "\tdelta\n\tepsilon".into(),
            },
            &ws,
            None,
        )
        .expect("normalized ws");
        assert_eq!(edited.match_kind, Some(MatchKind::NormalizedWhitespace));
        assert_eq!(edited.new_content, "\tdelta\n\tepsilon\n");
    }

    #[test]
    fn rename_symbol_preserves_comments_and_strings() {
        let tmp = TempDir::new().expect("tempdir");
        let orig = "// call old_fn later\npub fn old_fn() -> &'static str {\n    \"old_fn\"\n}\npub fn caller() -> &'static str { old_fn() }\n";
        fs::write(tmp.path().join("r.rs"), orig).expect("write");
        let ws = test_ws(&tmp);

        let edited = compile(
            &EditIntent::RenameSymbol {
                file: "r.rs".into(),
                symbol: "old_fn".into(),
                to: "new_fn".into(),
            },
            &ws,
            None,
        )
        .expect("rename");
        assert!(edited.new_content.contains("// call old_fn later"));
        assert!(edited.new_content.contains("\"old_fn\""));
        assert!(edited.new_content.contains("pub fn new_fn()"));
        assert!(edited.new_content.contains("{ new_fn() }"));
    }

    proptest! {
        #[test]
        fn valid_rust_body_replacements_never_introduce_syntax_errors(val in -1000i32..1000i32) {
            let tmp = TempDir::new().expect("tempdir");
            let orig = "pub fn f() -> i32 {\n    0\n}\n";
            fs::write(tmp.path().join("p.rs"), orig).expect("write");
            let ws = Workspace::new(tmp.path().to_path_buf()).expect("ws");
            let res = compile(
                &EditIntent::ReplaceSymbolBody {
                    file: "p.rs".into(),
                    symbol: "f".into(),
                    new_body: format!("let x = {val};\nx"),
                },
                &ws,
                None,
            );
            prop_assert!(res.is_ok());
            let edited = res.expect("ok");
            let ok = verify_no_new_syntax_errors(
                "p.rs",
                kodai_index::LanguageId::Rust,
                orig,
                &edited.new_content,
            )
            .is_ok();
            prop_assert!(ok);
        }
    }
}
