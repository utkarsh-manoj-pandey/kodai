//! Simple JSON session persistence under `<data>/sessions/`.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use kodai_providers::Message;
use kodai_safety::redact_secrets;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Maximum serialized session file size loaded into memory (16 MiB).
const MAX_SESSION_FILE_BYTES: u64 = 16 * 1024 * 1024;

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

    /// Save or overwrite a session record atomically (validated ID, redacted secrets, `0600` mode, `sync_all`).
    pub fn save(&self, record: &SessionRecord) -> Result<(), SessionError> {
        validate_session_id(&record.id)?;
        fs::create_dir_all(&self.dir)?;
        let mut sanitized = record.clone();
        sanitized.goal = redact_secrets(&sanitized.goal);
        for msg in &mut sanitized.messages {
            msg.content = redact_secrets(&msg.content);
        }
        let path = self.dir.join(format!("{}.json", sanitized.id));
        let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = self.dir.join(format!(
            ".{}.{}-{seq}.json.tmp",
            sanitized.id,
            std::process::id()
        ));
        let json = serde_json::to_string_pretty(&sanitized)?;
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        if let Err(err) = file
            .write_all(json.as_bytes())
            .and_then(|()| file.sync_all())
        {
            let _ = fs::remove_file(&tmp);
            return Err(err.into());
        }
        drop(file);
        if let Err(err) = fs::rename(&tmp, &path) {
            let _ = fs::remove_file(&tmp);
            return Err(err.into());
        }
        Ok(())
    }

    /// Load a session by validated ID with a strict file-size cap.
    pub fn load(&self, id: &str) -> Result<SessionRecord, SessionError> {
        validate_session_id(id)?;
        let path = self.dir.join(format!("{id}.json"));
        let file = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(SessionError::NotFound(id.to_string()));
            }
            Err(e) => return Err(e.into()),
        };
        let mut raw = String::new();
        file.take(MAX_SESSION_FILE_BYTES + 1)
            .read_to_string(&mut raw)?;
        if raw.len() as u64 > MAX_SESSION_FILE_BYTES {
            return Err(SessionError::Io(std::io::Error::other(format!(
                "session '{id}' exceeds {MAX_SESSION_FILE_BYTES} bytes"
            ))));
        }
        Ok(serde_json::from_str(&raw)?)
    }

    /// List saved sessions, newest first (bounded per-file read).
    pub fn list(&self) -> Result<Vec<SessionRecord>, SessionError> {
        if !self.dir.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.dir)?.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("json") {
                if let Ok(file) = File::open(&p) {
                    let mut raw = String::new();
                    if file
                        .take(MAX_SESSION_FILE_BYTES + 1)
                        .read_to_string(&mut raw)
                        .is_ok()
                        && raw.len() as u64 <= MAX_SESSION_FILE_BYTES
                    {
                        if let Ok(rec) = serde_json::from_str::<SessionRecord>(&raw) {
                            out.push(rec);
                        }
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
