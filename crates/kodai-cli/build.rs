//! Build script capturing target triple and optional git commit hash.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

fn main() {
    let target = std::env::var("TARGET").unwrap_or_else(|_| "unknown".to_string());
    println!("cargo:rustc-env=KODAI_TARGET_TRIPLE={target}");

    let head_path = Path::new("../../.git/HEAD");
    if head_path.exists() {
        println!("cargo:rerun-if-changed={}", head_path.display());
        if let Ok(head) = fs::read_to_string(head_path) {
            if let Some(ref_rel) = head.trim().strip_prefix("ref: ") {
                let ref_path = Path::new("../../.git").join(ref_rel);
                if ref_path.exists() {
                    println!("cargo:rerun-if-changed={}", ref_path.display());
                }
            }
        }
    }

    let git_hash = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=KODAI_GIT_HASH={git_hash}");
}
