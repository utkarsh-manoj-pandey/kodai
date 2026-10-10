use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct FileEntry {
    pub path: String,
    pub relative_path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_sec: u64,
    pub extension: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct WorkspaceIndex {
    pub root: String,
    pub total_files: usize,
    pub total_dirs: usize,
    pub total_size_bytes: u64,
    pub entries: Vec<FileEntry>,
}

pub struct IndexOptions {
    pub max_depth: usize,
    pub max_files: usize,
    pub include_hidden: bool,
    pub custom_ignores: Vec<String>,
}

impl Default for IndexOptions {
    fn default() -> Self {
        Self {
            max_depth: 8,
            max_files: 50_000,
            include_hidden: false,
            custom_ignores: Vec::new(),
        }
    }
}

pub fn is_ignored(name: &str, ignores: &HashSet<String>) -> bool {
    if ignores.contains(name) {
        return true;
    }
    // Default ignore list for high speed and low memory
    matches!(
        name,
        ".git"
            | "node_modules"
            | "target"
            | "__pycache__"
            | ".venv"
            | "venv"
            | ".idea"
            | ".vscode"
            | "dist"
            | "build"
            | ".next"
            | ".cache"
            | ".pytest_cache"
            | ".mypy_cache"
            | ".ruff_cache"
            | "coverage"
            | ".tox"
    )
}

pub fn index_workspace<P: AsRef<Path>>(root: P, options: &IndexOptions) -> WorkspaceIndex {
    let root_path = root.as_ref();
    let root_str = root_path.to_string_lossy().to_string();

    let mut ignores = HashSet::new();
    for ig in &options.custom_ignores {
        ignores.insert(ig.clone());
    }

    // Try reading .gitignore if present in root
    let gitignore_path = root_path.join(".gitignore");
    if let Ok(content) = fs::read_to_string(&gitignore_path) {
        for line in content.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() && !trimmed.starts_with('#') {
                ignores.insert(trimmed.trim_matches('/').to_string());
            }
        }
    }

    let mut entries = Vec::new();
    let mut total_files = 0;
    let mut total_dirs = 0;
    let mut total_size = 0u64;

    scan_dir_recursive(
        root_path,
        root_path,
        0,
        options.max_depth,
        options.max_files,
        options.include_hidden,
        &ignores,
        &mut entries,
        &mut total_files,
        &mut total_dirs,
        &mut total_size,
    );

    WorkspaceIndex {
        root: root_str,
        total_files,
        total_dirs,
        total_size_bytes: total_size,
        entries,
    }
}

fn scan_dir_recursive(
    current: &Path,
    root: &Path,
    current_depth: usize,
    max_depth: usize,
    max_files: usize,
    include_hidden: bool,
    ignores: &HashSet<String>,
    entries: &mut Vec<FileEntry>,
    total_files: &mut usize,
    total_dirs: &mut usize,
    total_size: &mut u64,
) {
    if current_depth > max_depth || entries.len() >= max_files {
        return;
    }

    let read_res = fs::read_dir(current);
    if read_res.is_err() {
        return;
    }
    let read_dir = read_res.unwrap();

    let mut dir_entries: Vec<PathBuf> = read_dir
        .filter_map(|e| e.ok().map(|ent| ent.path()))
        .collect();

    // Sort alphabetically for deterministic output
    dir_entries.sort();

    for path in dir_entries {
        if entries.len() >= max_files {
            break;
        }

        let file_name = match path.file_name() {
            Some(n) => n.to_string_lossy().to_string(),
            None => continue,
        };

        if !include_hidden && file_name.starts_with('.') && file_name != "." && file_name != ".." {
            if file_name != ".env" && file_name != ".gitignore" && file_name != ".kodai" {
                continue;
            }
        }

        if is_ignored(&file_name, ignores) {
            continue;
        }

        let metadata = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };

        let is_dir = metadata.is_dir();
        let size = if is_dir { 0 } else { metadata.len() };
        let modified_sec = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let relative_path = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .to_string();

        let extension = path
            .extension()
            .map(|ext| ext.to_string_lossy().to_string());

        if is_dir {
            *total_dirs += 1;
        } else {
            *total_files += 1;
            *total_size += size;
        }

        entries.push(FileEntry {
            path: path.to_string_lossy().to_string(),
            relative_path,
            is_dir,
            size,
            modified_sec,
            extension,
        });

        if is_dir && !metadata.file_type().is_symlink() {
            scan_dir_recursive(
                &path,
                root,
                current_depth + 1,
                max_depth,
                max_files,
                include_hidden,
                ignores,
                entries,
                total_files,
                total_dirs,
                total_size,
            );
        }
    }
}

pub fn render_tree<P: AsRef<Path>>(root: P, max_depth: usize) -> String {
    let mut output = String::new();
    let root_path = root.as_ref();
    let root_name = root_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".to_string());

    output.push_str(&format!("{}/\n", root_name));
    let mut ignores = HashSet::new();
    let gitignore = root_path.join(".gitignore");
    if let Ok(c) = fs::read_to_string(gitignore) {
        for line in c.lines() {
            let t = line.trim();
            if !t.is_empty() && !t.starts_with('#') {
                ignores.insert(t.trim_matches('/').to_string());
            }
        }
    }

    render_tree_recursive(root_path, "", 0, max_depth, &ignores, &mut output);
    output
}

fn render_tree_recursive(
    dir: &Path,
    prefix: &str,
    depth: usize,
    max_depth: usize,
    ignores: &HashSet<String>,
    output: &mut String,
) {
    if depth >= max_depth {
        return;
    }

    let mut entries: Vec<_> = match fs::read_dir(dir) {
        Ok(rd) => rd.filter_map(|e| e.ok()).collect(),
        Err(_) => return,
    };

    entries.sort_by_key(|e| e.file_name());

    let filtered: Vec<_> = entries
        .into_iter()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if is_ignored(&name, ignores) {
                return false;
            }
            if name.starts_with('.') && name != ".env" && name != ".gitignore" {
                return false;
            }
            true
        })
        .collect();

    let count = filtered.len();
    for (i, entry) in filtered.into_iter().enumerate() {
        let is_last = i == count - 1;
        let branch = if is_last { "└── " } else { "├── " };
        let next_prefix = if is_last {
            format!("{}    ", prefix)
        } else {
            format!("{}│   ", prefix)
        };

        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);

        if is_dir {
            output.push_str(&format!("{}{}{}/\n", prefix, branch, name));
            render_tree_recursive(&path, &next_prefix, depth + 1, max_depth, ignores, output);
        } else {
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            output.push_str(&format!("{}{}{} ({})\n", prefix, branch, name, format_size(size)));
        }
    }
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{} B", bytes)
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}
