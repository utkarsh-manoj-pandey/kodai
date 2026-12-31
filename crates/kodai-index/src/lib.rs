//! SQLite repository index with FTS5, incremental BLAKE3 hashing, debounced `notify` watcher,
//! and lazy feature-gated tree-sitter symbol/import extraction.

#![forbid(unsafe_code)]

pub mod error;
pub mod extract;
pub mod indexer;
pub mod language;
pub mod store;
pub mod watcher;

pub use error::IndexError;
pub use extract::{extract_file, ExtractedImport, ExtractedSymbol, FileExtraction};
pub use indexer::{
    index_path, index_paths_batch, index_workspace, is_binary_bytes, join_normalized,
    normalize_rel_path, FileIndexStatus, IndexController, IndexReport, IndexerConfig,
    DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_FTS_BYTES, DEFAULT_MAX_QUEUE_ITEMS,
};
pub use language::{compiled_languages, LanguageId};
pub use store::{
    levenshtein, sanitize_fts_query, FileRecord, FileUpsert, FtsHit, ImportRecord, IndexStats,
    IndexStore, OwnedFileUpsert, ReferenceHit, SymbolRecord, MAX_QUERY_RESULTS,
};
pub use watcher::{IndexWatcher, DEFAULT_DEBOUNCE};

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn incremental_index_handles_update_delete_rename_gitignore_and_huge_files() {
        let tmp = TempDir::new().expect("tempdir");
        fs::write(tmp.path().join(".gitignore"), "ignored.rs\n").expect("write gitignore");
        fs::write(tmp.path().join(".kodaiignore"), "kodai_ignored.py\n").expect("write kignore");
        fs::write(tmp.path().join("ignored.rs"), "fn nope() {}\n").expect("write ignored");
        fs::write(tmp.path().join("kodai_ignored.py"), "def nope(): pass\n").expect("write kig");
        fs::write(tmp.path().join("big.rs"), "a".repeat(2048)).expect("write big");
        fs::write(tmp.path().join("bin.dat"), b"hello\0world").expect("write bin");

        fs::create_dir_all(tmp.path().join("src")).expect("mkdir");
        fs::write(
            tmp.path().join("src/helper.rs"),
            "/// Helpful adder\npub fn add_nums(a: i32, b: i32) -> i32 { a + b }\n",
        )
        .expect("write helper");
        fs::write(
            tmp.path().join("src/main.rs"),
            "use crate::helper::add_nums;\nfn main() { let _ = add_nums(1, 2); }\n",
        )
        .expect("write main");

        let mut store = IndexStore::open_workspace(tmp.path()).expect("open store");
        let cfg = IndexerConfig {
            max_file_bytes: 1024,
            ..IndexerConfig::default()
        };
        let ctrl = IndexController::new();

        let r1 = index_workspace(tmp.path(), &mut store, &cfg, &ctrl).expect("index 1");
        assert_eq!(r1.files_updated, 4); // .gitignore, .kodaiignore, src/helper.rs, src/main.rs
        assert_eq!(r1.files_skipped, 2); // big.rs, bin.dat

        // Second pass skips unchanged files
        let r2 = index_workspace(tmp.path(), &mut store, &cfg, &ctrl).expect("index 2");
        assert_eq!(r2.files_updated, 0);
        assert_eq!(r2.files_unchanged, 4);

        // Queries
        let helper_syms = store.symbols_in_file("src/helper.rs").expect("syms");
        assert!(helper_syms
            .iter()
            .any(|s| s.name == "add_nums" && s.kind == "fn"));
        assert_eq!(helper_syms[0].start_line, 1); // includes doc comment

        let fuzzy = store.find_symbol("add_num", true, 5).expect("fuzzy");
        assert!(fuzzy.iter().any(|s| s.name == "add_nums"));

        let deps = store.dependents_of_file("src/helper.rs").expect("deps");
        assert_eq!(deps, vec!["src/main.rs"]);

        let fts = store.fts_search("add_nums", 10).expect("fts");
        assert_eq!(fts.len(), 2);

        // Untrusted FTS query with operators does not error
        let safe = store
            .fts_search("add_nums: (foo*) \"bar\"", 10)
            .expect("safe fts");
        assert!(safe.len() <= 10);

        // Rename helper.rs -> math.rs and remove
        fs::rename(
            tmp.path().join("src/helper.rs"),
            tmp.path().join("src/math.rs"),
        )
        .expect("rename");
        let r3 = index_workspace(tmp.path(), &mut store, &cfg, &ctrl).expect("index 3");
        assert_eq!(r3.files_updated, 1);
        assert_eq!(r3.files_removed, 1);
        assert!(store
            .symbols_in_file("src/helper.rs")
            .expect("gone")
            .is_empty());
        assert!(!store
            .symbols_in_file("src/math.rs")
            .expect("moved")
            .is_empty());
    }

    #[test]
    fn extract_covers_python_js_ts_go() {
        let py = "class Greeter:\n    def hello(self, name):\n        return name\nimport os\n";
        let py_ex = extract_file(LanguageId::Python, py).expect("py");
        assert!(py_ex
            .symbols
            .iter()
            .any(|s| s.name == "Greeter" && s.kind == "class"));
        assert!(py_ex
            .symbols
            .iter()
            .any(|s| s.name == "hello" && s.parent_idx.is_some()));
        assert!(py_ex.imports.iter().any(|i| i.target == "os"));

        let js =
            "import { foo } from './foo';\nexport class Box { open() {} }\nfunction run() {}\n";
        let js_ex = extract_file(LanguageId::JavaScript, js).expect("js");
        assert!(js_ex.symbols.iter().any(|s| s.name == "run"));
        assert!(js_ex.symbols.iter().any(|s| s.name == "Box"));
        assert!(js_ex.imports.iter().any(|i| i.target == "./foo"));

        let ts = "import type { User } from './user';\nexport interface Api { id: string }\nexport function createUser(u: User) {}\n";
        let ts_ex = extract_file(LanguageId::TypeScript, ts).expect("ts");
        assert!(ts_ex
            .symbols
            .iter()
            .any(|s| s.name == "Api" && s.kind == "interface"));
        assert!(ts_ex.symbols.iter().any(|s| s.name == "createUser"));
        assert!(ts_ex.imports.iter().any(|i| i.target == "./user"));

        let go = "package main\nimport \"context\"\ntype Worker struct{}\nfunc (w *Worker) Run(ctx context.Context) {}\nfunc main() {}\n";
        let go_ex = extract_file(LanguageId::Go, go).expect("go");
        assert!(go_ex.symbols.iter().any(|s| s.name == "Worker"));
        assert!(go_ex
            .symbols
            .iter()
            .any(|s| s.name == "Run" && s.kind == "method"));
        assert!(go_ex.symbols.iter().any(|s| s.name == "main"));
        assert!(go_ex.imports.iter().any(|i| i.target == "context"));
    }

    #[test]
    fn controller_pause_halts_indexing() {
        let tmp = TempDir::new().expect("tempdir");
        fs::write(tmp.path().join("a.rs"), "fn a() {}\n").expect("write");
        let mut store = IndexStore::open_workspace(tmp.path()).expect("open");
        let ctrl = IndexController::new();
        ctrl.pause();
        let report =
            index_workspace(tmp.path(), &mut store, &IndexerConfig::default(), &ctrl).expect("run");
        assert!(report.paused);
        assert_eq!(report.files_updated, 0);
    }

    #[tokio::test]
    async fn watcher_updates_index_on_file_write() {
        let tmp = TempDir::new().expect("tempdir");
        let store = IndexStore::open_workspace(tmp.path()).expect("open");
        let db_path = store.db_path().to_path_buf();
        drop(store);

        let watcher = IndexWatcher::start(
            tmp.path().to_path_buf(),
            db_path.clone(),
            IndexerConfig::default(),
            IndexController::new(),
            std::time::Duration::from_millis(80),
        )
        .expect("start watcher");

        fs::write(tmp.path().join("live.rs"), "pub fn watch_me() {}\n").expect("write");
        let mut found = false;
        for _ in 0..25 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            let reopened = IndexStore::open(&db_path).expect("reopen");
            if !reopened
                .find_symbol("watch_me", false, 5)
                .expect("query")
                .is_empty()
            {
                found = true;
                break;
            }
        }
        watcher.stop();
        assert!(found, "debounced watcher should index live.rs");
    }
}
