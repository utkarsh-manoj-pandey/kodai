//! Debounced `notify` file watcher feeding incremental updates through a bounded queue.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::{mpsc, Notify};
use tokio_util::sync::CancellationToken;

use crate::error::IndexError;
use crate::indexer::{
    index_paths_batch, index_workspace, is_ignored_dir_name, IndexController, IndexerConfig,
};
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
        let needs_rescan = Arc::new(AtomicBool::new(false));
        let cb_needs_rescan = Arc::clone(&needs_rescan);
        let rescan_notify = Arc::new(Notify::new());
        let cb_rescan_notify = Arc::clone(&rescan_notify);
        let cb_root = workspace_root.clone();

        let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
            match res {
                Ok(event) => {
                    for p in event.paths {
                        if should_ignore_path(&cb_root, &p) {
                            continue;
                        }
                        // Non-blocking bounded send: mark rescan needed if queue overflows.
                        if tx.try_send(p).is_err() {
                            cb_needs_rescan.store(true, Ordering::Release);
                            cb_rescan_notify.notify_one();
                        }
                    }
                }
                Err(_) => {
                    cb_needs_rescan.store(true, Ordering::Release);
                    cb_rescan_notify.notify_one();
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
            let mut store_opt: Option<IndexStore> = None;
            loop {
                if !controller.is_paused()
                    && (needs_rescan.load(Ordering::Acquire) || !pending.is_empty())
                {
                    let do_rescan = needs_rescan.swap(false, Ordering::AcqRel);
                    let batch: Vec<PathBuf> = std::mem::take(&mut pending).into_iter().collect();
                    let ws_root = workspace_root.clone();
                    let db_p = db_path.clone();
                    let cfg_c = cfg.clone();
                    let ctrl_c = controller.clone();
                    let joined = tokio::task::spawn_blocking(move || {
                        let mut st = match store_opt {
                            Some(s) => s,
                            None => match IndexStore::open(&db_p) {
                                Ok(s) => s,
                                Err(_) => return (None, do_rescan),
                            },
                        };
                        let failed_rescan = if do_rescan {
                            match index_workspace(&ws_root, &mut st, &cfg_c, &ctrl_c) {
                                Ok(report) => report.paused,
                                Err(_) => true,
                            }
                        } else {
                            let _ = index_paths_batch(&ws_root, &batch, &mut st, &cfg_c);
                            false
                        };
                        (Some(st), failed_rescan)
                    })
                    .await;
                    match joined {
                        Ok((next_store, retry_rescan)) => {
                            store_opt = next_store;
                            if retry_rescan {
                                needs_rescan.store(true, Ordering::Release);
                            }
                        }
                        Err(_) => {
                            store_opt = None;
                            if do_rescan {
                                needs_rescan.store(true, Ordering::Release);
                            }
                        }
                    }
                    continue;
                }

                let retry_wait = controller.is_paused()
                    && (!pending.is_empty() || needs_rescan.load(Ordering::Acquire));

                tokio::select! {
                    () = task_cancel.cancelled() => break,
                    () = rescan_notify.notified() => {},
                    () = tokio::time::sleep(debounce.max(Duration::from_millis(100))), if retry_wait => {},
                    maybe_path = rx.recv() => {
                        match maybe_path {
                            Some(p) => {
                                if pending.len() < queue_cap {
                                    pending.insert(p);
                                } else {
                                    needs_rescan.store(true, Ordering::Release);
                                }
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
                                                } else {
                                                    needs_rescan.store(true, Ordering::Release);
                                                }
                                            } else {
                                                return;
                                            }
                                        }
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

fn should_ignore_path(workspace_root: &Path, path: &Path) -> bool {
    let rel = path.strip_prefix(workspace_root).unwrap_or(path);
    rel.components().any(|c| {
        let s = c.as_os_str().to_string_lossy();
        is_ignored_dir_name(s.as_ref())
    })
}
