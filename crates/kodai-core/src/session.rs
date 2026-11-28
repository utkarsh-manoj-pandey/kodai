//! Simple JSON session persistence under `<data>/sessions/`.

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use kodai_providers::Message;
use serde::{Deserialize, Serialize};
use thiserror::Error;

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
        format!("sess-{ts}-{}", std::process::id())
    }

    /// Save or overwrite a session record.
    pub fn save(&self, record: &SessionRecord) -> Result<(), SessionError> {
        fs::create_dir_all(&self.dir)?;
        let path = self.dir.join(format!("{}.json", record.id));
        let json = serde_json::to_string_pretty(record)?;
        fs::write(path, json)?;
        Ok(())
    }

    /// Load a session by ID.
    pub fn load(&self, id: &str) -> Result<SessionRecord, SessionError> {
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
