//! Deterministic signatures-only tree-shaped repository map (K9 prefix-stable).

use std::collections::{BTreeMap, BTreeSet};

use kodai_index::{IndexError, IndexStore, SymbolRecord};
use kodai_providers::estimate_tokens;
use serde::{Deserialize, Serialize};

/// Maximum per-file bonus from keyword hits in symbol names.
const MAX_SYMBOL_KEYWORD_BOOST: i64 = 2_400;

/// Relevance inputs for ranking files inside [`RepoMap::render`].
#[derive(Debug, Clone, Default)]
pub struct Focus {
    /// Current user goal text (tokenized for keyword overlap).
    pub goal: String,
    /// Workspace-relative files directly referenced or edited recently.
    pub touched_files: Vec<String>,
    /// Priority files for import-graph proximity expansion.
    pub focus_files: Vec<String>,
}

/// Rendered repo map entry metadata (useful for inspection & tests).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RankedFile {
    /// Workspace-relative path.
    pub path: String,
    /// Deterministic integer score (higher = more relevant).
    pub score: i64,
    /// Symbols included in signature form.
    pub symbols: Vec<String>,
}

/// Signatures-only repository map builder.
#[derive(Debug, Default)]
pub struct RepoMap;

impl RepoMap {
    /// Render a deterministic, tree-shaped, signatures-only repo map capped at `budget_tokens`.
    ///
    /// Guarantees byte-identical output for the same DB state, `budget_tokens`, and `focus`.
    pub fn render(
        store: &IndexStore,
        budget_tokens: usize,
        focus: &Focus,
    ) -> Result<String, IndexError> {
        let ranked = Self::rank_files(store, focus)?;
        if ranked.is_empty() || budget_tokens == 0 {
            return Ok(String::new());
        }

        // Select top files while measuring the exact rendered tree token count.
        let mut selected: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for entry in ranked {
            let mut candidate = selected.clone();
            let mut included_syms = Vec::new();
            candidate.insert(entry.path.clone(), Vec::new());
            let base_rendered = format_tree(&candidate);
            if estimate_tokens(&base_rendered).tokens > budget_tokens {
                if selected.is_empty() {
                    continue;
                }
                break;
            }
            for sig in entry.symbols {
                included_syms.push(sig);
                candidate.insert(entry.path.clone(), included_syms.clone());
                if estimate_tokens(&format_tree(&candidate)).tokens > budget_tokens {
                    included_syms.pop();
                    break;
                }
            }
            selected.insert(entry.path, included_syms);
            if estimate_tokens(&format_tree(&selected)).tokens >= budget_tokens {
                break;
            }
        }

        Ok(format_tree(&selected))
    }

    /// Compute deterministic relevance scores across all indexed files.
    pub fn rank_files(store: &IndexStore, focus: &Focus) -> Result<Vec<RankedFile>, IndexError> {
        let paths = store.all_file_paths()?;
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let symbols = store.all_symbols(50_000)?;
        let imports = store.all_imports()?;

        let mut sym_by_file: BTreeMap<String, Vec<SymbolRecord>> = BTreeMap::new();
        for s in symbols {
            sym_by_file.entry(s.file_path.clone()).or_default().push(s);
        }

        let keywords = extract_keywords(&focus.goal);
        let touched: BTreeSet<&str> = focus.touched_files.iter().map(String::as_str).collect();
        let focus_set: BTreeSet<&str> = focus.focus_files.iter().map(String::as_str).collect();

        // Ensure focus and touched files always have their symbols fetched even past 50k symbols.
        for path in focus_set.iter().chain(touched.iter()) {
            if !sym_by_file.contains_key(*path) {
                let extra = store.symbols_in_file(path)?;
                if !extra.is_empty() {
                    sym_by_file.insert((*path).to_string(), extra);
                }
            }
        }

        // Build adjacency maps for proximity and PageRank-style centrality.
        let path_set: BTreeSet<&str> = paths.iter().map(String::as_str).collect();
        let mut out_edges: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        let mut in_edges: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for imp in &imports {
            if let Some(dst) = imp.resolved_path.as_deref() {
                if path_set.contains(imp.file_path.as_str()) && path_set.contains(dst) {
                    out_edges
                        .entry(imp.file_path.as_str())
                        .or_default()
                        .insert(dst);
                    in_edges
                        .entry(dst)
                        .or_default()
                        .insert(imp.file_path.as_str());
                }
            }
        }

        // Fixed-iteration deterministic PageRank (scaled to integer 0..1000).
        let centrality = compute_pagerank(&paths, &out_edges, &in_edges);

        // One-hop import proximity around focus + touched files.
        let mut neighbors: BTreeSet<&str> = BTreeSet::new();
        for seed in focus_set.iter().chain(touched.iter()) {
            if let Some(outs) = out_edges.get(seed) {
                neighbors.extend(outs.iter().copied());
            }
            if let Some(ins) = in_edges.get(seed) {
                neighbors.extend(ins.iter().copied());
            }
        }

        let mut ranked = Vec::with_capacity(paths.len());
        for path in &paths {
            let mut score: i64 = *centrality.get(path.as_str()).unwrap_or(&0);
            if focus_set.contains(path.as_str()) {
                score += 5_000;
            }
            if touched.contains(path.as_str()) {
                score += 3_000;
            }
            if neighbors.contains(path.as_str()) {
                score += 1_500;
            }

            let path_lower = path.to_ascii_lowercase();
            for kw in &keywords {
                if path_lower.contains(kw) {
                    score += 1_000;
                }
            }

            let mut file_syms = sym_by_file.remove(path).unwrap_or_default();
            file_syms.sort_by(|a, b| {
                a.start_line
                    .cmp(&b.start_line)
                    .then_with(|| a.name.cmp(&b.name))
            });
            let mut sym_kw_hits = 0i64;
            let mut sigs = Vec::new();
            for sym in file_syms {
                let name_lower = sym.name.to_ascii_lowercase();
                for kw in &keywords {
                    if name_lower.contains(kw) {
                        sym_kw_hits += 1;
                    }
                }
                let label = if let Some(p) = &sym.parent_name {
                    format!("{p}::{} — {}", sym.name, sym.signature)
                } else {
                    let sig = sym.signature.trim();
                    let already_prefixed = sig.starts_with(&sym.kind)
                        || sig.starts_with("pub ")
                        || sig.starts_with("async ")
                        || sig.starts_with("export ")
                        || sig.starts_with("def ")
                        || sig.starts_with("class ")
                        || sig.starts_with("func ")
                        || sig.starts_with("function ")
                        || sig.starts_with("type ")
                        || sig.starts_with("interface ")
                        || sig.starts_with("struct ")
                        || sig.starts_with("enum ")
                        || sig.starts_with("trait ")
                        || sig.starts_with("impl ");
                    if already_prefixed {
                        sig.to_string()
                    } else {
                        format!("{} {sig}", sym.kind)
                    }
                };
                sigs.push(label);
            }
            score += (sym_kw_hits * 600).min(MAX_SYMBOL_KEYWORD_BOOST);

            ranked.push(RankedFile {
                path: path.clone(),
                score,
                symbols: sigs,
            });
        }

        // Strict deterministic tie-break: highest score first, then lexicographical path.
        ranked.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.path.cmp(&b.path)));
        Ok(ranked)
    }
}

fn compute_pagerank<'a>(
    paths: &'a [String],
    out_edges: &BTreeMap<&'a str, BTreeSet<&'a str>>,
    in_edges: &BTreeMap<&'a str, BTreeSet<&'a str>>,
) -> BTreeMap<&'a str, i64> {
    let n = paths.len() as f64;
    let init = 1.0 / n;
    let damping = 0.85;
    let mut rank: BTreeMap<&'a str, f64> = paths.iter().map(|p| (p.as_str(), init)).collect();

    for _ in 0..8 {
        let dangling: f64 = paths
            .iter()
            .filter(|p| out_edges.get(p.as_str()).is_none_or(BTreeSet::is_empty))
            .map(|p| rank.get(p.as_str()).copied().unwrap_or(0.0))
            .sum();
        let base = (1.0 - damping) / n + damping * dangling / n;
        let mut next: BTreeMap<&'a str, f64> = BTreeMap::new();
        for p in paths {
            let mut sum = 0.0;
            if let Some(ins) = in_edges.get(p.as_str()) {
                for src in ins {
                    let deg = out_edges.get(src).map_or(1, BTreeSet::len) as f64;
                    sum += rank.get(src).copied().unwrap_or(0.0) / deg;
                }
            }
            next.insert(p.as_str(), base + damping * sum);
        }
        rank = next;
    }

    let max_r = rank
        .values()
        .copied()
        .fold(0.0_f64, f64::max)
        .max(f64::EPSILON);
    rank.into_iter()
        .map(|(k, v)| (k, ((v / max_r) * 1000.0).round() as i64))
        .collect()
}

fn extract_keywords(goal: &str) -> Vec<String> {
    let stop = [
        "the", "and", "for", "with", "from", "into", "that", "this", "add", "fix", "update",
        "make", "use", "run",
    ];
    let mut kws: BTreeSet<String> = BTreeSet::new();
    for tok in goal.split(|c: char| !c.is_alphanumeric() && c != '_') {
        let lower = tok.to_ascii_lowercase();
        if lower.len() >= 3 && !stop.contains(&lower.as_str()) {
            kws.insert(lower);
        }
    }
    kws.into_iter().collect()
}

fn format_tree(selected: &BTreeMap<String, Vec<String>>) -> String {
    let mut out = String::new();
    let mut last_dir: Option<String> = None;

    for (path, syms) in selected {
        let (dir, file_name) = match path.rsplit_once('/') {
            Some((d, f)) => (Some(d.to_string()), f),
            None => (None, path.as_str()),
        };
        if dir != last_dir {
            if let Some(ref d) = dir {
                out.push_str(&format!("{d}/\n"));
            }
            last_dir = dir;
        }
        let indent = if last_dir.is_some() { "  " } else { "" };
        out.push_str(&format!("{indent}{file_name}\n"));
        for sig in syms {
            out.push_str(&format!("{indent}  · {sig}\n"));
        }
    }
    out.trim_end().to_string()
}
