//! Debounced `notify` file watcher feeding incremental updates through a bounded queue.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::error::IndexError;
use crate::indexer::{index_path, IndexController, IndexerConfig};
use crate::store::IndexStore;

/// Default debounce window for coalescing bursts of file-system events.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(250);

/// Running debounced watcher handle (stops cleanly when cancelled or dropped).
pub struct IndexWatcher {
    _watcher: RecommendedWatcher,
    cancel: CancellationToken,
}

impl IndexWatcher {
    /// Start watching `workspace_root`, updating the SQLite database at `db_path` incrementally.
    pub fn start(
        workspace_root: PathBuf,
        db_path: PathBuf,
        cfg: IndexerConfig,
        controller: IndexController,
        debounce: Duration,
    ) -> Result<Self, IndexError> {
        let queue_cap = cfg.max_queue_items.max(16);
        let (tx, mut rx) = mpsc::channel::<PathBuf>(queue_cap);
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();

        let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
            if let Ok(event) = res {
                for p in event.paths {
                    if should_ignore_path(&p) {
                        continue;
                    }
                    // Non-blocking bounded send: drop excess bursts; manual/periodic rescan reconciles.
                    let _ = tx.try_send(p);
                }
            }
        })
        .map_err(|err| IndexError::Watch {
            path: workspace_root.clone(),
            message: err.to_string(),
        })?;

        watcher
            .watch(&workspace_root, RecursiveMode::Recursive)
            .map_err(|err| IndexError::Watch {
                path: workspace_root.clone(),
                message: err.to_string(),
            })?;

        tokio::spawn(async move {
            let mut pending = BTreeSet::<PathBuf>::new();
            let mut store_opt = IndexStore::open(&db_path).ok();
            loop {
                tokio::select! {
                    () = task_cancel.cancelled() => break,
                    maybe_path = rx.recv() => {
                        match maybe_path {
                            Some(p) => {
                                pending.insert(p);
                                // Debounce window to coalesce rapid editor writes/renames.
                                let deadline = tokio::time::sleep(debounce);
                                tokio::pin!(deadline);
                                loop {
                                    tokio::select! {
                                        () = task_cancel.cancelled() => return,
                                        () = &mut deadline => break,
                                        more = rx.recv() => {
                                            if let Some(mp) = more {
                                                if pending.len() < queue_cap {
                                                    pending.insert(mp);
                                                }
                                            } else {
                                                return;
                                            }
                                        }
                                    }
                                }
                                if controller.is_paused() {
                                    continue;
                                }
                                if store_opt.is_none() {
                                    store_opt = IndexStore::open(&db_path).ok();
                                }
                                if let Some(store) = store_opt.as_mut() {
                                    for path in std::mem::take(&mut pending) {
                                        let _ = index_path(&workspace_root, &path, store, &cfg);
                                    }
                                }
                            }
                            None => break,
                        }
                    }
                }
            }
        });

        Ok(Self {
            _watcher: watcher,
            cancel,
        })
    }

    /// Stop the background watcher task.
    pub fn stop(&self) {
        self.cancel.cancel();
    }
}

impl Drop for IndexWatcher {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn should_ignore_path(path: &Path) -> bool {
    path.components().any(|c| {
        let s = c.as_os_str().to_string_lossy();
        matches!(
            s.as_ref(),
            ".git"
                | ".kodai"
                | "target"
                | "node_modules"
                | ".venv"
                | "venv"
                | "dist"
                | "build"
                | "__pycache__"
        )
    })
}
