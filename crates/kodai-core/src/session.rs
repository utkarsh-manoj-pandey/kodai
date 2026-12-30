//! Simple JSON session persistence under `<data>/sessions/`.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use kodai_providers::Message;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Monotonic counter preventing session ID collisions within the same second/PID.
static SESSION_SEQ: AtomicU64 = AtomicU64::new(0);

/// Persisted session record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    /// Session identifier.
    pub id: String,
    /// Unix timestamp in seconds when started.
    pub started_at: u64,
    /// User goal / task.
    pub goal: String,
    /// Workspace path.
    pub workspace: PathBuf,
    /// Outcome (`completed`, `step_limit`, `cancelled`, `in_progress`).
    pub outcome: String,
    /// Conversation messages.
    pub messages: Vec<Message>,
}

/// Errors from [`SessionStore`].
#[derive(Debug, Error)]
pub enum SessionError {
    /// IO failure.
    #[error("Session storage error: {0}")]
    Io(#[from] std::io::Error),
    /// Serialization error.
    #[error("Session serialization error: {0}")]
    Json(#[from] serde_json::Error),
    /// Session ID not found.
    #[error("Session '{0}' not found.")]
    NotFound(String),
}

/// File-backed session store.
#[derive(Debug, Clone)]
pub struct SessionStore {
    dir: PathBuf,
}

impl SessionStore {
    /// Create a [`SessionStore`] rooted at `data_dir/sessions`.
    #[must_use]
    pub fn new(data_dir: &std::path::Path) -> Self {
        Self {
            dir: data_dir.join("sessions"),
        }
    }

    /// Generate a new unique session ID.
    #[must_use]
    pub fn new_id() -> String {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
        format!("sess-{ts}-{}-{seq}", std::process::id())
    }

    /// Save or overwrite a session record atomically (with ID validation and `0600` permissions).
    pub fn save(&self, record: &SessionRecord) -> Result<(), SessionError> {
        validate_session_id(&record.id)?;
        fs::create_dir_all(&self.dir)?;
        let path = self.dir.join(format!("{}.json", record.id));
        let tmp = self.dir.join(format!(".{}.json.tmp", record.id));
        let json = serde_json::to_string_pretty(record)?;
        fs::write(&tmp, json)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// Load a session by validated ID.
    pub fn load(&self, id: &str) -> Result<SessionRecord, SessionError> {
        validate_session_id(id)?;
        let path = self.dir.join(format!("{id}.json"));
        if !path.exists() {
            return Err(SessionError::NotFound(id.to_string()));
        }
        let raw = fs::read_to_string(path)?;
        Ok(serde_json::from_str(&raw)?)
    }

    /// List all saved sessions, newest first.
    pub fn list(&self) -> Result<Vec<SessionRecord>, SessionError> {
        if !self.dir.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.dir)?.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("json") {
                if let Ok(raw) = fs::read_to_string(&p) {
                    if let Ok(rec) = serde_json::from_str::<SessionRecord>(&raw) {
                        out.push(rec);
                    }
                }
            }
        }
        out.sort_by(|a, b| {
            b.started_at
                .cmp(&a.started_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        Ok(out)
    }
}

fn validate_session_id(id: &str) -> Result<(), SessionError> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(SessionError::NotFound(id.to_string()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn session_store_rejects_traversal_and_generates_unique_ids() {
        let tmp = TempDir::new().expect("tempdir");
        let store = SessionStore::new(tmp.path());
        assert!(store.load("../secret").is_err());
        assert!(store.load("a/b").is_err());
        assert_ne!(SessionStore::new_id(), SessionStore::new_id());
    }
}
