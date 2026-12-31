//! K9 Hibernate: disk-capped LRU KV-cache snapshot store, `llama-server` slot save/restore
//! client, and idle unload tracker.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::manifest::{
    atomic_write_file, read_file_to_string_capped, validate_loopback_url, MAX_CONFIG_FILE_BYTES,
};
use crate::provider::{KvSnapshot, SnapshotKey};

/// Default KV snapshot disk cache limit (512 MiB).
pub const DEFAULT_KV_CACHE_DISK_BYTES: u64 = 512 * 1024 * 1024;

/// Metadata row tracked in `<cache>/kv/kv_index.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KvCacheEntry {
    /// Deterministic filename stem (SHA-256 hex of [`SnapshotKey`]).
    pub key_hash: String,
    /// Size in bytes of the saved snapshot file.
    pub size_bytes: u64,
    /// Last access timestamp (Unix seconds) for LRU eviction.
    pub last_access_secs: u64,
    /// Monotonic sequence tie-breaker for accurate LRU ordering within the same second.
    #[serde(default)]
    pub last_access_seq: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct KvIndexFile {
    entries: BTreeMap<String, KvCacheEntry>,
    #[serde(default)]
    next_seq: u64,
}

/// Manages `<cache>/kv/` snapshot files with hard disk cap + LRU eviction.
#[derive(Debug, Clone)]
pub struct KvCacheStore {
    dir: PathBuf,
    max_disk_bytes: u64,
    lock: Arc<Mutex<()>>,
}

impl KvCacheStore {
    /// Create a store rooted at `cache_dir` with `max_disk_bytes` cap.
    #[must_use]
    pub fn new(cache_dir: PathBuf, max_disk_bytes: u64) -> Self {
        Self {
            dir: cache_dir,
            max_disk_bytes,
            lock: Arc::new(Mutex::new(())),
        }
    }

    /// Root directory where snapshot files are stored.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Compute the canonical length-prefixed SHA-256 hex filename stem for `key`.
    #[must_use]
    pub fn key_hash(key: &SnapshotKey) -> String {
        let mut h = Sha256::new();
        hash_lp_bytes(&mut h, key.model_sha256.as_bytes());
        hash_lp_bytes(&mut h, key.quant.as_bytes());
        h.update(key.ctx_size.to_le_bytes());
        hash_lp_bytes(&mut h, key.kv_type.as_bytes());
        hash_lp_bytes(&mut h, key.engine_version.as_bytes());
        hash_lp_bytes(&mut h, key.prefix_hash.as_bytes());
        let digest = h.finalize();
        let mut hex = String::with_capacity(64);
        for b in digest {
            hex.push_str(&format!("{b:02x}"));
        }
        hex
    }

    /// Snapshot filename passed to `llama-server`'s `/slots/{id}?action=save|restore`.
    #[must_use]
    pub fn filename_for(key: &SnapshotKey) -> String {
        format!("{}.bin", Self::key_hash(key))
    }

    /// Record that `key` was written with `size_bytes`, prune orphaned `.bin` files,
    /// then evict LRU entries exceeding cap.
    ///
    /// Fails closed if `kv_index.json` is corrupt (preserving live `.bin` files) or
    /// if `size_bytes > max_disk_bytes`.
    pub fn record_saved(&self, key: &SnapshotKey, size_bytes: u64) -> Result<Vec<String>, String> {
        if size_bytes > self.max_disk_bytes {
            return Err(format!(
                "KV snapshot size ({size_bytes} bytes) exceeds configured disk cap ({} bytes)",
                self.max_disk_bytes
            ));
        }
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "kv cache lock poisoned".to_string())?;
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let mut index = self.load_index()?;
        let hash = Self::key_hash(key);
        let now = now_secs();
        index.next_seq = index.next_seq.saturating_add(1);
        let seq = index.next_seq;
        index.entries.insert(
            hash.clone(),
            KvCacheEntry {
                key_hash: hash,
                size_bytes,
                last_access_secs: now,
                last_access_seq: seq,
            },
        );
        self.prune_orphans(&index);
        let evicted = self.evict_lru(&mut index);
        self.save_index(&index)?;
        Ok(evicted)
    }

    /// Check whether `key`'s snapshot file exists on disk without mutating LRU state.
    #[must_use]
    pub fn exists(&self, key: &SnapshotKey) -> bool {
        self.dir.join(Self::filename_for(key)).exists()
    }

    /// Record that `key` exists on disk, update its LRU timestamp, and enforce disk cap.
    #[must_use]
    pub fn touch_if_present(&self, key: &SnapshotKey) -> bool {
        let Ok(_guard) = self.lock.lock() else {
            return false;
        };
        let filename = Self::filename_for(key);
        let full = self.dir.join(&filename);
        if !full.exists() {
            return false;
        }
        let Ok(mut index) = self.load_index() else {
            return false;
        };
        let hash = Self::key_hash(key);
        let Ok(size) = std::fs::metadata(&full).map(|m| m.len()) else {
            return false;
        };
        if size > self.max_disk_bytes {
            return false;
        }
        index.next_seq = index.next_seq.saturating_add(1);
        let seq = index.next_seq;
        index.entries.insert(
            hash.clone(),
            KvCacheEntry {
                key_hash: hash,
                size_bytes: size,
                last_access_secs: now_secs(),
                last_access_seq: seq,
            },
        );
        let _ = self.evict_lru(&mut index);
        let _ = self.save_index(&index);
        true
    }

    /// Enforce `max_disk_bytes` via LRU eviction and prune untracked `.bin` orphans.
    /// Fails closed (preserving files on disk) if `kv_index.json` cannot be parsed.
    pub fn enforce_budget(&self) -> Result<Vec<String>, String> {
        let mut index = self.load_index()?;
        let evicted = self.evict_lru(&mut index);
        if !evicted.is_empty() {
            self.save_index(&index)?;
        }
        self.prune_orphans(&index);
        Ok(evicted)
    }

    fn prune_orphans(&self, index: &KvIndexFile) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("bin") {
                continue;
            }
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                if !index.entries.contains_key(stem) {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }

    /// Evict oldest entries until total size fits within `max_disk_bytes`.
    fn evict_lru(&self, index: &mut KvIndexFile) -> Vec<String> {
        let mut total: u64 = index.entries.values().map(|e| e.size_bytes).sum();
        if total <= self.max_disk_bytes {
            return Vec::new();
        }
        let mut ordered: Vec<(u64, u64, String, u64)> = index
            .entries
            .values()
            .map(|e| {
                (
                    e.last_access_secs,
                    e.last_access_seq,
                    e.key_hash.clone(),
                    e.size_bytes,
                )
            })
            .collect();
        ordered.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });

        let mut evicted = Vec::new();
        for (_, _, hash, sz) in ordered {
            if total <= self.max_disk_bytes {
                break;
            }
            let file_path = self.dir.join(format!("{hash}.bin"));
            let _ = std::fs::remove_file(file_path);
            index.entries.remove(&hash);
            total = total.saturating_sub(sz);
            evicted.push(hash);
        }
        evicted
    }

    /// Return current tracked entry count (0 if missing or unreadable).
    #[must_use]
    pub fn len(&self) -> usize {
        self.load_index().map(|i| i.entries.len()).unwrap_or(0)
    }

    /// Return true when no snapshot entries are tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn index_path(&self) -> PathBuf {
        self.dir.join("kv_index.json")
    }

    fn load_index(&self) -> Result<KvIndexFile, String> {
        let path = self.index_path();
        if !path.exists() {
            return Ok(KvIndexFile::default());
        }
        let raw = read_file_to_string_capped(&path, MAX_CONFIG_FILE_BYTES, "read kv_index.json")
            .map_err(|e| format!("failed to read kv index '{}': {e}", path.display()))?;
        serde_json::from_str(&raw).map_err(|e| {
            format!(
                "corrupt kv index '{}' (refusing to prune snapshots): {e}",
                path.display()
            )
        })
    }

    fn save_index(&self, index: &KvIndexFile) -> Result<(), String> {
        let json = serde_json::to_string_pretty(index).map_err(|e| e.to_string())?;
        atomic_write_file(&self.index_path(), json.as_bytes(), "write kv_index.json")
            .map_err(|e| e.to_string())
    }
}

fn hash_lp_bytes(h: &mut Sha256, bytes: &[u8]) {
    h.update((bytes.len() as u64).to_le_bytes());
    h.update(bytes);
}

/// Real [`KvSnapshot`] client targeting `llama-server`'s `/slots/{id}?action=save|restore`.
///
/// Engines that do not expose `/slots` (404/405/501) return `Ok(false)` on restore cleanly.
#[derive(Debug, Clone)]
pub struct LlamaSlotKvSnapshot {
    base_url: String,
    api_key: String,
    slot_id: u32,
    store: KvCacheStore,
    client: reqwest::Client,
}

impl LlamaSlotKvSnapshot {
    /// Create a snapshot client bound to a loopback `llama-server`.
    pub fn new(
        base_url: String,
        api_key: String,
        slot_id: u32,
        store: KvCacheStore,
    ) -> Result<Self, String> {
        validate_loopback_url(&base_url)?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key,
            slot_id,
            store,
            client,
        })
    }
}

#[async_trait]
impl KvSnapshot for LlamaSlotKvSnapshot {
    async fn save(&self, key: &SnapshotKey) -> Result<(), String> {
        std::fs::create_dir_all(self.store.dir()).map_err(|e| e.to_string())?;
        let filename = KvCacheStore::filename_for(key);
        let url = format!("{}/slots/{}?action=save", self.base_url, self.slot_id);
        let resp = self
            .client
            .post(&url)
            .header(AUTHORIZATION, format!("Bearer {}", self.api_key))
            .header(CONTENT_TYPE, "application/json")
            .json(&serde_json::json!({ "filename": filename }))
            .send()
            .await
            .map_err(|e| format!("slot save request failed: {e}"))?;

        if matches!(resp.status().as_u16(), 404 | 405 | 501) {
            return Ok(());
        }
        if !resp.status().is_success() {
            return Err(format!("slot save returned HTTP {}", resp.status()));
        }
        let file_path = self.store.dir().join(&filename);
        let size = std::fs::metadata(&file_path)
            .map_err(|e| {
                format!(
                    "slot save reported HTTP 200 but snapshot file '{}' is missing: {e}",
                    file_path.display()
                )
            })?
            .len();
        if let Err(err) = self.store.record_saved(key, size) {
            if size > self.store.max_disk_bytes {
                let _ = std::fs::remove_file(&file_path);
            }
            return Err(err);
        }
        Ok(())
    }

    async fn restore(&self, key: &SnapshotKey) -> Result<bool, String> {
        let filename = KvCacheStore::filename_for(key);
        if !self.store.exists(key) {
            return Ok(false);
        }
        let url = format!("{}/slots/{}?action=restore", self.base_url, self.slot_id);
        let resp = self
            .client
            .post(&url)
            .header(AUTHORIZATION, format!("Bearer {}", self.api_key))
            .header(CONTENT_TYPE, "application/json")
            .json(&serde_json::json!({ "filename": filename }))
            .send()
            .await
            .map_err(|e| format!("slot restore request failed: {e}"))?;

        if matches!(resp.status().as_u16(), 404 | 405 | 501) {
            return Ok(false);
        }
        if !resp.status().is_success() {
            return Ok(false);
        }
        // Only bump LRU timestamp after HTTP restore actually succeeds.
        let _ = self.store.touch_if_present(key);
        Ok(true)
    }
}

/// Lifecycle state for K9 idle unload + transparent reload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelLifecycleState {
    /// Engine loaded and ready.
    Active,
    /// Snapshot saved and sidecar unloaded due to idle timeout or pressure.
    Hibernated,
    /// Transparently restarting and restoring snapshot ("waking model…").
    Waking,
}

/// Tracks `idle_unload_minutes` and emits state transitions for UI notices.
#[derive(Debug, Clone)]
pub struct IdleUnloader {
    idle_timeout: Duration,
    last_activity: Instant,
    state: ModelLifecycleState,
}

impl IdleUnloader {
    /// Create a tracker that unloads after `idle_unload_minutes` (`0` disables idle unload).
    #[must_use]
    pub fn new(idle_unload_minutes: u32) -> Self {
        Self {
            idle_timeout: Duration::from_secs(u64::from(idle_unload_minutes) * 60),
            last_activity: Instant::now(),
            state: ModelLifecycleState::Active,
        }
    }

    /// Record request activity.
    pub fn mark_active(&mut self) {
        self.last_activity = Instant::now();
        self.state = ModelLifecycleState::Active;
    }

    /// Current lifecycle state.
    #[must_use]
    pub const fn state(&self) -> ModelLifecycleState {
        self.state
    }

    /// True if idle unload is enabled and the timeout has elapsed while [`ModelLifecycleState::Active`].
    #[must_use]
    pub fn should_unload_at(&self, now: Instant) -> bool {
        !self.idle_timeout.is_zero()
            && self.state == ModelLifecycleState::Active
            && now.saturating_duration_since(self.last_activity) >= self.idle_timeout
    }

    /// Mark engine hibernated after saving snapshot and stopping sidecar.
    pub fn mark_hibernated(&mut self) {
        self.state = ModelLifecycleState::Hibernated;
    }

    /// Transition from hibernated to waking; returns UI status message if wake is needed.
    pub fn begin_wake(&mut self) -> Option<&'static str> {
        if self.state == ModelLifecycleState::Hibernated {
            self.state = ModelLifecycleState::Waking;
            Some("waking model…")
        } else {
            None
        }
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn sample_key(prefix: &str) -> SnapshotKey {
        SnapshotKey {
            model_sha256: "abc".into(),
            quant: "Q4_K_M".into(),
            ctx_size: 4096,
            kv_type: "f16".into(),
            engine_version: "b12110".into(),
            prefix_hash: prefix.into(),
        }
    }

    #[test]
    fn kv_store_lru_eviction_enforces_disk_cap() {
        let tmp = TempDir::new().expect("tempdir");
        let store = KvCacheStore::new(tmp.path().to_path_buf(), 150);
        let k1 = sample_key("p1");
        let k2 = sample_key("p2");

        let f1 = tmp.path().join(KvCacheStore::filename_for(&k1));
        let f2 = tmp.path().join(KvCacheStore::filename_for(&k2));
        std::fs::write(&f1, vec![0u8; 100]).expect("write f1");
        store.record_saved(&k1, 100).expect("save k1");
        assert!(f1.exists());

        std::fs::write(&f2, vec![0u8; 100]).expect("write f2");
        let evicted = store.record_saved(&k2, 100).expect("save k2");
        assert_eq!(evicted.len(), 1);
        assert!(!f1.exists());
        assert!(f2.exists());
    }

    #[tokio::test]
    async fn llama_slot_save_restore_and_unsupported_fallback() {
        let tmp = TempDir::new().expect("tempdir");
        let store = KvCacheStore::new(tmp.path().to_path_buf(), 1024 * 1024);
        let k = sample_key("stable_v1");
        let save_dir = tmp.path().to_path_buf();

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.expect("accept");
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.expect("read");
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                if req.contains("action=save") {
                    let fname = KvCacheStore::filename_for(&SnapshotKey {
                        model_sha256: "abc".into(),
                        quant: "Q4_K_M".into(),
                        ctx_size: 4096,
                        kv_type: "f16".into(),
                        engine_version: "b12110".into(),
                        prefix_hash: "stable_v1".into(),
                    });
                    std::fs::write(save_dir.join(fname), b"kv-bytes").expect("write kv");
                    let _ = sock
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                        .await;
                } else if req.contains("action=restore") {
                    let _ = sock
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                        .await;
                } else {
                    let _ = sock
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                        .await;
                }
            }
        });

        let client = LlamaSlotKvSnapshot::new(format!("http://{addr}"), "secret".into(), 0, store)
            .expect("client");
        client.save(&k).await.expect("save");
        assert!(client.restore(&k).await.expect("restore hit"));
        // Different key -> cache miss returns Ok(false)
        let miss = sample_key("other_prefix");
        assert!(!client.restore(&miss).await.expect("restore miss"));

        let _ = server.await;
    }

    #[test]
    fn idle_unloader_tracks_timeout_and_wake_message() {
        let mut unloader = IdleUnloader::new(1);
        let t0 = Instant::now();
        assert!(!unloader.should_unload_at(t0 + Duration::from_secs(30)));
        assert!(unloader.should_unload_at(t0 + Duration::from_secs(61)));
        unloader.mark_hibernated();
        assert_eq!(unloader.begin_wake(), Some("waking model…"));
        unloader.mark_active();
        assert_eq!(unloader.begin_wake(), None);
    }

    #[test]
    fn kv_store_fails_closed_on_corrupt_index_and_rejects_oversize_or_non_loopback() {
        let tmp = TempDir::new().expect("tempdir");
        let store = KvCacheStore::new(tmp.path().to_path_buf(), 100);
        let live_bin = tmp.path().join("keep.bin");
        std::fs::write(&live_bin, b"live-data").expect("write bin");
        std::fs::write(tmp.path().join("kv_index.json"), b"{not valid json").expect("write bad");

        let k = sample_key("p1");
        assert!(store.record_saved(&k, 10).is_err());
        assert!(live_bin.exists());

        assert!(store.record_saved(&k, 101).is_err());
        assert!(LlamaSlotKvSnapshot::new(
            "http://example.com:8080".into(),
            "secret".into(),
            0,
            store,
        )
        .is_err());
    }
}
