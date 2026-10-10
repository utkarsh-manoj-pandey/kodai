use crate::indexer::is_ignored;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use walkdir::WalkDir;

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct SearchMatch {
    pub file: String,
    pub relative_path: String,
    pub line_number: usize,
    pub line_content: String,
    pub match_start: usize,
    pub match_end: usize,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct SearchResult {
    pub query: String,
    pub is_regex: bool,
    pub total_matches: usize,
    pub matches: Vec<SearchMatch>,
    pub files_searched: usize,
}

pub fn is_binary_file(path: &Path) -> bool {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(_) => return true,
    };
    let mut buffer = [0u8; 1024];
    let bytes_read = match file.read(&mut buffer) {
        Ok(n) => n,
        Err(_) => return true,
    };
    buffer[..bytes_read].contains(&0)
}

pub fn search_code<P: AsRef<Path>>(
    root: P,
    query: &str,
    is_regex: bool,
    max_results: usize,
    file_filter: Option<&str>,
) -> SearchResult {
    let root_path = root.as_ref();
    let mut matches = Vec::new();
    let mut files_searched = 0;

    let regex_pattern = if is_regex {
        Regex::new(query).ok()
    } else {
        Regex::new(&regex::escape(query)).ok()
    };

    let filter_re = file_filter.and_then(|f| Regex::new(f).ok());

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

    let walker = WalkDir::new(root_path)
        .max_depth(10)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            if is_ignored(&name, &ignores) {
                return false;
            }
            if name.starts_with('.') && name != ".env" && name != ".gitignore" {
                return false;
            }
            true
        });

    for entry in walker.filter_map(|e| e.ok()) {
        if matches.len() >= max_results {
            break;
        }

        let path = entry.path();
        if !path.is_file() {
            continue;
        }

        let rel_path = path
            .strip_prefix(root_path)
            .unwrap_or(path)
            .to_string_lossy()
            .to_string();

        if let Some(ref fre) = filter_re {
            if !fre.is_match(&rel_path) {
                continue;
            }
        }

        // Avoid files larger than 10MB to maintain low memory
        if let Ok(meta) = path.metadata() {
            if meta.len() > 10 * 1024 * 1024 {
                continue;
            }
        }

        if is_binary_file(path) {
            continue;
        }

        files_searched += 1;

        if let Ok(file) = File::open(path) {
            let reader = BufReader::new(file);
            for (line_idx, line_res) in reader.lines().enumerate() {
                if matches.len() >= max_results {
                    break;
                }

                if let Ok(line) = line_res {
                    if let Some(ref re) = regex_pattern {
                        if let Some(mat) = re.find(&line) {
                            matches.push(SearchMatch {
                                file: path.to_string_lossy().to_string(),
                                relative_path: rel_path.clone(),
                                line_number: line_idx + 1,
                                line_content: line.trim_end().to_string(),
                                match_start: mat.start(),
                                match_end: mat.end(),
                            });
                        }
                    }
                }
            }
        }
    }

    SearchResult {
        query: query.to_string(),
        is_regex,
        total_matches: matches.len(),
        matches,
        files_searched,
    }
}

pub fn find_files<P: AsRef<Path>>(
    root: P,
    pattern: &str,
    max_results: usize,
) -> Vec<String> {
    let root_path = root.as_ref();
    let re = match Regex::new(pattern) {
        Ok(r) => r,
        Err(_) => match Regex::new(&regex::escape(pattern)) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        },
    };

    let mut results = Vec::new();
    let ignores = HashSet::new();

    let walker = WalkDir::new(root_path)
        .max_depth(10)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            !is_ignored(&name, &ignores)
        });

    for entry in walker.filter_map(|e| e.ok()) {
        if results.len() >= max_results {
            break;
        }
        let path = entry.path();
        let rel_path = path
            .strip_prefix(root_path)
            .unwrap_or(path)
            .to_string_lossy()
            .to_string();

        if re.is_match(&rel_path) {
            results.push(rel_path);
        }
    }

    results
}
