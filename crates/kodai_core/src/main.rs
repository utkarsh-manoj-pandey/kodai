use std::env;
use std::path::Path;

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        eprintln!("kodai_native v0.1.0 - Ultra-fast coding agent native engine");
        eprintln!("Usage:");
        eprintln!("  kodai_native index <path> [--depth N]");
        eprintln!("  kodai_native tree <path> [--depth N]");
        eprintln!("  kodai_native search <path> <query> [--regex]");
        eprintln!("  kodai_native find <path> <pattern>");
        eprintln!("  kodai_native diff <old_file> <new_file>");
        eprintln!("  kodai_native tokens <text>");
        eprintln!("  kodai_native run <command> [--cwd <path>]");
        std::process::exit(1);
    }

    match args[1].as_str() {
        "index" => {
            let path = args.get(2).map(|s| s.as_str()).unwrap_or(".");
            let opts = kodai_core::IndexOptions::default();
            let index = kodai_core::index_workspace(path, &opts);
            println!("{}", serde_json::to_string_pretty(&index).unwrap());
        }
        "tree" => {
            let path = args.get(2).map(|s| s.as_str()).unwrap_or(".");
            let tree = kodai_core::render_tree(path, 4);
            println!("{}", tree);
        }
        "search" => {
            if args.len() < 4 {
                eprintln!("Usage: kodai_native search <path> <query> [--regex]");
                std::process::exit(1);
            }
            let path = &args[2];
            let query = &args[3];
            let is_regex = args.iter().any(|a| a == "--regex");
            let res = kodai_core::search_code(path, query, is_regex, 100, None);
            println!("{}", serde_json::to_string_pretty(&res).unwrap());
        }
        "find" => {
            if args.len() < 4 {
                eprintln!("Usage: kodai_native find <path> <pattern>");
                std::process::exit(1);
            }
            let path = &args[2];
            let pattern = &args[3];
            let files = kodai_core::find_files(path, pattern, 100);
            println!("{}", serde_json::to_string_pretty(&files).unwrap());
        }
        "diff" => {
            if args.len() < 4 {
                eprintln!("Usage: kodai_native diff <old_file> <new_file>");
                std::process::exit(1);
            }
            let old_f = &args[2];
            let new_f = &args[3];
            let old_text = std::fs::read_to_string(old_f).unwrap_or_default();
            let new_text = std::fs::read_to_string(new_f).unwrap_or_default();
            let diff = kodai_core::generate_unified_diff(&old_text, &new_text, old_f);
            println!("{}", diff.diff_text);
        }
        "tokens" => {
            let text = args.get(2).map(|s| s.as_str()).unwrap_or("");
            let count = kodai_core::count_tokens(text);
            println!("{}", count);
        }
        "run" => {
            if args.len() < 3 {
                eprintln!("Usage: kodai_native run <command> [--cwd <path>]");
                std::process::exit(1);
            }
            let cmd = &args[2];
            let cwd = args.iter().position(|a| a == "--cwd").and_then(|idx| args.get(idx + 1)).map(Path::new);
            let out = kodai_core::run_sandboxed_command(cmd, cwd, 30_000, None);
            println!("{}", serde_json::to_string_pretty(&out).unwrap());
        }
        other => {
            eprintln!("Unknown command: {}", other);
            std::process::exit(1);
        }
    }
}
