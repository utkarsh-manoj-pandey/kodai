//! Path confinement, protected-path enforcement, TOCTOU-hardened opens,
//! read-before-write tracking, and atomic writes.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use thiserror::Error;

/// Embedded default protected-paths policy (`rules/protected_paths.toml`).
const DEFAULT_PROTECTED_PATHS_TOML: &str = include_str!("../../../rules/protected_paths.toml");

/// Maximum allowed input path length in bytes.
pub const MAX_PATH_INPUT_BYTES: usize = 4096;

/// Maximum file size hashed during read-before-write verification (64 MiB).
const MAX_FINGERPRINT_BYTES: u64 = 64 * 1024 * 1024;

/// Streaming buffer size for SHA-256 computation (64 KiB).
const HASH_BUF_BYTES: usize = 64 * 1024;

/// Maximum retries for atomic file replacement on transient sharing violations.
const ATOMIC_WRITE_RETRIES: usize = 5;

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// Requested filesystem access kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Access {
    /// Read file or list directory.
    Read,
    /// Modify existing file.
    Write,
    /// Create new file or directory.
    Create,
    /// Delete file or directory.
    Delete,
    /// Execute file.
    Exec,
}

/// Canonical, confined path guaranteed to sit inside an allowed workspace root
/// and outside protected paths for the requested [`Access`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SafePath {
    inner: PathBuf,
    parent_canonical: Option<PathBuf>,
}

impl SafePath {
    /// Borrow the underlying canonical [`Path`].
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.inner
    }

    /// Consume and return the underlying [`PathBuf`].
    #[must_use]
    pub fn into_path_buf(self) -> PathBuf {
        self.inner
    }
}

impl AsRef<Path> for SafePath {
    fn as_ref(&self) -> &Path {
        &self.inner
    }
}

impl fmt::Display for SafePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.inner.display())
    }
}

/// Fingerprint recorded when a file is read or created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFingerprint {
    /// SHA-256 of the file contents at read/create time.
    pub sha256: [u8; 32],
    /// Last modification timestamp, if available.
    pub mtime: Option<SystemTime>,
    /// File length in bytes.
    pub size: u64,
}

impl FileFingerprint {
    /// Compute a fingerprint from raw bytes and metadata.
    #[must_use]
    pub fn from_bytes_and_meta(bytes: &[u8], meta: Option<&fs::Metadata>) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let digest: [u8; 32] = hasher.finalize().into();
        Self {
            sha256: digest,
            mtime: meta.and_then(|m| m.modified().ok()),
            size: bytes.len() as u64,
        }
    }

    /// Compute a fingerprint by streaming `path` (bounded to 64 MiB).
    pub fn from_path(path: &Path) -> Result<Self, std::io::Error> {
        let file = File::open(path)?;
        fingerprint_from_file(file)
    }
}

fn fingerprint_from_file(file: File) -> Result<FileFingerprint, std::io::Error> {
    let meta = file.metadata().ok();
    let mut reader = file.take(MAX_FINGERPRINT_BYTES.saturating_add(1));
    let mut hasher = Sha256::new();
    let mut buf = [0u8; HASH_BUF_BYTES];
    let mut size = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size = size.saturating_add(n as u64);
        if size > MAX_FINGERPRINT_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("file exceeds fingerprint size cap ({MAX_FINGERPRINT_BYTES} bytes)"),
            ));
        }
        hasher.update(&buf[..n]);
    }
    let digest: [u8; 32] = hasher.finalize().into();
    Ok(FileFingerprint {
        sha256: digest,
        mtime: meta.and_then(|m| m.modified().ok()),
        size,
    })
}

/// Reason a path operation was denied.
#[derive(Debug, Error)]
pub enum PathDenied {
    /// Input syntax is invalid or uses disallowed Windows/URI/control constructs.
    #[error(
        "Path '{input}' was rejected.\n\
         Why: {reason}\n\
         Try: pass a relative path inside the workspace without special prefixes or control characters."
    )]
    InvalidSyntax {
        /// Original input string.
        input: String,
        /// Specific reason.
        reason: String,
    },

    /// Path resolves outside all allowed roots (including via `..` or symlinks).
    #[error(
        "Path '{input}' escapes allowed workspace roots.\n\
         Why: resolved location is outside the workspace boundary.\n\
         Try: operate only on files inside the active workspace."
    )]
    OutsideWorkspace {
        /// Original input string.
        input: String,
    },

    /// Path matches a protected-path rule.
    #[error(
        "Access ({access:?}) to protected path '{input}' is denied.\n\
         Why: {rule}\n\
         Try: edit a non-protected project file or update explicit policy rules if intended."
    )]
    Protected {
        /// Original input string.
        input: String,
        /// Requested access.
        access: Access,
        /// Rule or pattern that matched.
        rule: String,
    },

    /// File was not read before write.
    #[error(
        "Read-before-write required for '{path}'.\n\
         Why: file has not been read or created in this session.\n\
         Try: call `read_file` on '{path}' before modifying it."
    )]
    ReadBeforeWrite {
        /// Path string.
        path: String,
    },

    /// File changed on disk since last read.
    #[error(
        "External change detected on '{path}'.\n\
         Why: file hash/size changed on disk since it was last read.\n\
         Try: re-read '{path}' with `read_file` before retrying the edit."
    )]
    ExternalChange {
        /// Path string.
        path: String,
    },

    /// Underlying filesystem error or TOCTOU mismatch.
    #[error(
        "Filesystem check failed for '{input}'.\n\
         Why: {reason}\n\
         Try: verify the file exists and permissions allow access."
    )]
    Io {
        /// Original input string.
        input: String,
        /// Failure detail.
        reason: String,
    },
}

#[derive(Debug, Deserialize)]
struct ProtectedPathsToml {
    protected: ProtectedGlobsToml,
    os: OsProtectedToml,
}

#[derive(Debug, Deserialize)]
struct ProtectedGlobsToml {
    write_deny_globs: Vec<String>,
    read_deny_globs: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)] // Each OS target reads its own field via #[cfg].
struct OsProtectedToml {
    unix: OsEntryToml,
    windows: OsEntryToml,
    macos: OsEntryToml,
}

#[derive(Debug, Deserialize)]
struct OsEntryToml {
    system_prefixes: Vec<String>,
    home_relative_deny: Vec<String>,
}

/// Compiled protected-path matcher.
#[derive(Debug, Clone)]
pub struct ProtectedPaths {
    write_globs: GlobSet,
    read_globs: GlobSet,
    system_prefixes: Vec<String>,
    home_relative: Vec<String>,
}

impl ProtectedPaths {
    /// Load the embedded default `rules/protected_paths.toml`.
    pub fn load_default() -> Result<Self, PathDenied> {
        Self::from_toml_str(DEFAULT_PROTECTED_PATHS_TOML)
    }

    /// Parse protected paths from a TOML string.
    pub fn from_toml_str(raw: &str) -> Result<Self, PathDenied> {
        let parsed: ProtectedPathsToml = toml::from_str(raw).map_err(|e| PathDenied::Io {
            input: "protected_paths.toml".to_string(),
            reason: format!("invalid protected paths TOML: {e}"),
        })?;

        let write_globs = build_case_insensitive_globset(&parsed.protected.write_deny_globs)?;
        let read_globs = build_case_insensitive_globset(&parsed.protected.read_deny_globs)?;

        let mut system_prefixes = Vec::new();
        let mut home_relative = Vec::new();

        #[cfg(target_os = "windows")]
        let os_entry = &parsed.os.windows;
        #[cfg(target_os = "macos")]
        let os_entry = &parsed.os.macos;
        #[cfg(all(unix, not(target_os = "macos")))]
        let os_entry = &parsed.os.unix;
        #[cfg(not(any(unix, windows)))]
        let os_entry = &parsed.os.unix;

        for p in &os_entry.system_prefixes {
            system_prefixes.push(normalize_for_match(p));
        }
        for p in &os_entry.home_relative_deny {
            home_relative.push(normalize_for_match(p));
        }

        Ok(Self {
            write_globs,
            read_globs,
            system_prefixes,
            home_relative,
        })
    }

    fn check(&self, canonical: &Path, rel_str: &str, access: Access) -> Result<(), PathDenied> {
        let norm_rel = normalize_for_match(rel_str);
        let norm_full = normalize_for_match(&canonical.to_string_lossy());

        if matches!(access, Access::Read) {
            if self.read_globs.is_match(&norm_rel) || self.read_globs.is_match(&norm_full) {
                return Err(PathDenied::Protected {
                    input: rel_str.to_string(),
                    access,
                    rule: "matches read_deny_globs secret pattern".to_string(),
                });
            }
        } else if self.write_globs.is_match(&norm_rel) || self.write_globs.is_match(&norm_full) {
            return Err(PathDenied::Protected {
                input: rel_str.to_string(),
                access,
                rule: "matches write_deny_globs protected pattern".to_string(),
            });
        }

        for prefix in &self.system_prefixes {
            if norm_full == *prefix || norm_full.starts_with(&format!("{prefix}/")) {
                return Err(PathDenied::Protected {
                    input: rel_str.to_string(),
                    access,
                    rule: format!("inside protected system prefix '{prefix}'"),
                });
            }
        }

        if let Some(home_raw) = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
            .map(PathBuf::from)
        {
            let home_canon = dunce::canonicalize(&home_raw).unwrap_or(home_raw);
            let norm_home = normalize_for_match(&home_canon.to_string_lossy());
            if !norm_home.is_empty() {
                for rel_deny in &self.home_relative {
                    let target = format!("{norm_home}/{rel_deny}");
                    if norm_full == target || norm_full.starts_with(&format!("{target}/")) {
                        return Err(PathDenied::Protected {
                            input: rel_str.to_string(),
                            access,
                            rule: format!("inside protected home path '~/{rel_deny}'"),
                        });
                    }
                }
            }
        }

        Ok(())
    }
}

fn build_case_insensitive_globset(patterns: &[String]) -> Result<GlobSet, PathDenied> {
    let mut builder = GlobSetBuilder::new();
    for pat in patterns {
        let glob = GlobBuilder::new(pat)
            .case_insensitive(true)
            .build()
            .map_err(|e| PathDenied::Io {
                input: pat.clone(),
                reason: format!("invalid glob pattern: {e}"),
            })?;
        builder.add(glob);
    }
    builder.build().map_err(|e| PathDenied::Io {
        input: "globset".to_string(),
        reason: format!("failed to compile globset: {e}"),
    })
}

/// Maximum tracked read-before-write fingerprints retained per workspace.
pub const MAX_FINGERPRINTS: usize = 4_096;

#[derive(Debug, Clone)]
struct TrackedFile {
    fp: FileFingerprint,
    created: bool,
}

#[derive(Debug, Default)]
struct TrackedFiles {
    map: HashMap<PathBuf, TrackedFile>,
    order: VecDeque<PathBuf>,
}

impl TrackedFiles {
    fn insert(&mut self, path: PathBuf, fp: FileFingerprint, created: bool) {
        if let Some(existing) = self.map.get_mut(&path) {
            existing.fp = fp;
            existing.created |= created;
            return;
        }
        while self.map.len() >= MAX_FINGERPRINTS {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            } else {
                break;
            }
        }
        self.order.push_back(path.clone());
        self.map.insert(path, TrackedFile { fp, created });
    }
}

/// Workspace boundary and read-before-write state.
#[derive(Debug, Clone)]
pub struct Workspace {
    /// Canonical primary workspace root.
    pub root: PathBuf,
    /// All canonical allowed roots (always includes `root`).
    pub allowed_roots: Vec<PathBuf>,
    /// Protected-path rules.
    pub protected: ProtectedPaths,
    /// Single bounded FIFO-evicted table combining fingerprint and creation flag
    /// so `created` is never retained after its fingerprint is evicted.
    tracked: Arc<Mutex<TrackedFiles>>,
}

impl Workspace {
    /// Create a [`Workspace`] rooted at `root` with default protected paths.
    pub fn new(root: PathBuf) -> Result<Self, PathDenied> {
        let canonical = dunce::canonicalize(&root).map_err(|e| PathDenied::Io {
            input: root.display().to_string(),
            reason: format!("cannot canonicalize workspace root: {e}"),
        })?;
        Ok(Self {
            root: canonical.clone(),
            allowed_roots: vec![canonical],
            protected: ProtectedPaths::load_default()?,
            tracked: Arc::new(Mutex::new(TrackedFiles::default())),
        })
    }

    /// Add an extra allowed root (canonicalized).
    pub fn with_extra_root(mut self, extra: PathBuf) -> Result<Self, PathDenied> {
        let canonical = dunce::canonicalize(&extra).map_err(|e| PathDenied::Io {
            input: extra.display().to_string(),
            reason: format!("cannot canonicalize extra root: {e}"),
        })?;
        self.allowed_roots.push(canonical);
        Ok(self)
    }

    /// Record a file fingerprint after reading `path` (bounded FIFO up to [`MAX_FINGERPRINTS`]).
    pub fn record_read(&self, path: &SafePath, fingerprint: FileFingerprint) {
        if let Ok(mut guard) = self.tracked.lock() {
            guard.insert(path.as_path().to_path_buf(), fingerprint, false);
        }
    }

    /// Record that `path` was created in this session (bounded FIFO up to [`MAX_FINGERPRINTS`]).
    pub fn record_created(&self, path: &SafePath, fingerprint: FileFingerprint) {
        if let Ok(mut guard) = self.tracked.lock() {
            guard.insert(path.as_path().to_path_buf(), fingerprint, true);
        }
    }

    /// Verify `path` was read/created in this session and has not changed on disk.
    pub fn verify_unchanged_for_write(&self, path: &SafePath) -> Result<(), PathDenied> {
        let p = path.as_path();
        let expected = self.tracked.lock().ok().and_then(|g| g.map.get(p).cloned());

        let Some(entry) = expected else {
            return Err(PathDenied::ReadBeforeWrite {
                path: p.display().to_string(),
            });
        };

        let file = open_verified_read(path)?;
        let current = fingerprint_from_file(file).map_err(|e| PathDenied::Io {
            input: p.display().to_string(),
            reason: format!("failed to re-hash file before write: {e}"),
        })?;

        if current.sha256 != entry.fp.sha256 || current.size != entry.fp.size {
            return Err(PathDenied::ExternalChange {
                path: p.display().to_string(),
            });
        }
        let _ = entry.created;
        Ok(())
    }
}

/// Resolve and validate `input` against `ws` for the requested `access`.
pub fn resolve(ws: &Workspace, input: &str, access: Access) -> Result<SafePath, PathDenied> {
    validate_raw_input(input)?;

    let candidate = join_candidate(ws, input)?;

    let canonical = match access {
        Access::Read | Access::Exec | Access::Delete => {
            dunce::canonicalize(&candidate).map_err(|e| PathDenied::Io {
                input: input.to_string(),
                reason: format!("cannot resolve path: {e}"),
            })?
        }
        Access::Write | Access::Create => match fs::symlink_metadata(&candidate) {
            Ok(_) => dunce::canonicalize(&candidate).map_err(|e| PathDenied::Io {
                input: input.to_string(),
                reason: format!("cannot resolve existing target (or dangling symlink): {e}"),
            })?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                canonicalize_nonexistent(&candidate, input)?
            }
            Err(e) => {
                return Err(PathDenied::Io {
                    input: input.to_string(),
                    reason: format!("cannot inspect target path: {e}"),
                });
            }
        },
    };

    if !is_within_allowed_roots(&canonical, &ws.allowed_roots) {
        return Err(PathDenied::OutsideWorkspace {
            input: input.to_string(),
        });
    }

    let rel = canonical
        .strip_prefix(&ws.root)
        .unwrap_or(&canonical)
        .to_string_lossy()
        .replace('\\', "/");

    ws.protected.check(&canonical, &rel, access)?;

    let parent_canonical = canonical.parent().map(Path::to_path_buf);
    Ok(SafePath {
        inner: canonical,
        parent_canonical,
    })
}

/// Open an existing file for reading with TOCTOU symlink/identity hardening.
pub fn open_verified_read(path: &SafePath) -> Result<File, PathDenied> {
    let p = path.as_path();

    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let pre_meta = fs::symlink_metadata(p).map_err(|e| PathDenied::Io {
            input: p.display().to_string(),
            reason: format!("lstat failed: {e}"),
        })?;
        if pre_meta.file_type().is_symlink() {
            return Err(PathDenied::Io {
                input: p.display().to_string(),
                reason: "target became a symlink before open (TOCTOU guard)".to_string(),
            });
        }
        if !pre_meta.file_type().is_file() {
            return Err(PathDenied::Io {
                input: p.display().to_string(),
                reason: "target is not a regular file (FIFO/device/directory refused)".to_string(),
            });
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(p)
            .map_err(|e| PathDenied::Io {
                input: p.display().to_string(),
                reason: format!("open failed: {e}"),
            })?;
        let post_meta = file.metadata().map_err(|e| PathDenied::Io {
            input: p.display().to_string(),
            reason: format!("fstat failed: {e}"),
        })?;
        if !post_meta.file_type().is_file()
            || (pre_meta.dev(), pre_meta.ino()) != (post_meta.dev(), post_meta.ino())
        {
            return Err(PathDenied::Io {
                input: p.display().to_string(),
                reason: "file identity (dev/ino) changed between check and open".to_string(),
            });
        }
        Ok(file)
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        let pre_meta = fs::symlink_metadata(p).map_err(|e| PathDenied::Io {
            input: p.display().to_string(),
            reason: format!("symlink_metadata failed: {e}"),
        })?;
        if pre_meta.file_type().is_symlink()
            || pre_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || !pre_meta.file_type().is_file()
        {
            return Err(PathDenied::Io {
                input: p.display().to_string(),
                reason: "target is a symlink/reparse point or not a regular file".to_string(),
            });
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(p)
            .map_err(|e| PathDenied::Io {
                input: p.display().to_string(),
                reason: format!("open failed: {e}"),
            })?;
        let post_meta = file.metadata().map_err(|e| PathDenied::Io {
            input: p.display().to_string(),
            reason: format!("handle metadata check failed: {e}"),
        })?;
        if !post_meta.file_type().is_file()
            || post_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        {
            return Err(PathDenied::Io {
                input: p.display().to_string(),
                reason: "file handle refers to a reparse point or non-regular file".to_string(),
            });
        }
        let re_canon = dunce::canonicalize(p).map_err(|e| PathDenied::Io {
            input: p.display().to_string(),
            reason: format!("re-canonicalize failed: {e}"),
        })?;
        if normalize_for_match(&re_canon.to_string_lossy())
            != normalize_for_match(&p.to_string_lossy())
        {
            return Err(PathDenied::Io {
                input: p.display().to_string(),
                reason: "path target changed between check and open".to_string(),
            });
        }
        Ok(file)
    }

    #[cfg(not(any(unix, windows)))]
    {
        let file = OpenOptions::new()
            .read(true)
            .open(p)
            .map_err(|e| PathDenied::Io {
                input: p.display().to_string(),
                reason: format!("open failed: {e}"),
            })?;
        let re_canon = dunce::canonicalize(p).map_err(|e| PathDenied::Io {
            input: p.display().to_string(),
            reason: format!("re-canonicalize failed: {e}"),
        })?;
        if normalize_for_match(&re_canon.to_string_lossy())
            != normalize_for_match(&p.to_string_lossy())
        {
            return Err(PathDenied::Io {
                input: p.display().to_string(),
                reason: "path target changed between check and open".to_string(),
            });
        }
        Ok(file)
    }
}

/// Atomically write `bytes` to `target` while also verifying `target` remains inside `ws`.
pub fn atomic_write_in(ws: &Workspace, target: &SafePath, bytes: &[u8]) -> Result<(), PathDenied> {
    if !is_within_allowed_roots(target.as_path(), &ws.allowed_roots) {
        return Err(PathDenied::OutsideWorkspace {
            input: target.as_path().display().to_string(),
        });
    }
    atomic_write(target, bytes)
}

/// Atomically write `bytes` to `target` using a temp file in the same directory,
/// `sync_all()`, and bounded-retry rename/persist, preserving Unix permissions and
/// rejecting symlink swaps on the destination or its parent directory chain.
pub fn atomic_write(target: &SafePath, bytes: &[u8]) -> Result<(), PathDenied> {
    let dest = target.as_path();
    let parent = dest.parent().ok_or_else(|| PathDenied::Io {
        input: dest.display().to_string(),
        reason: "target has no parent directory".to_string(),
    })?;
    let expected_parent = target.parent_canonical.as_deref().unwrap_or(parent);

    // Verify no existing ancestor of `parent` was swapped with a symlink before mkdir.
    verify_parent_ancestors_no_symlink(parent, dest)?;

    fs::create_dir_all(parent).map_err(|e| PathDenied::Io {
        input: dest.display().to_string(),
        reason: format!("failed to create parent directories: {e}"),
    })?;

    verify_parent_matches_canonical(parent, expected_parent, dest)?;

    // Guard against symlink swap of destination using `symlink_metadata` (never `metadata`).
    let existing_perms = match fs::symlink_metadata(dest) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || is_reparse_point(&meta) {
                return Err(PathDenied::Io {
                    input: dest.display().to_string(),
                    reason: "refusing to overwrite symlink target (TOCTOU guard)".to_string(),
                });
            }
            Some(meta.permissions())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(PathDenied::Io {
                input: dest.display().to_string(),
                reason: format!("symlink_metadata failed for target: {e}"),
            });
        }
    };

    let mut last_err = None;
    for attempt in 0..ATOMIC_WRITE_RETRIES {
        let mut tmp = NamedTempFile::new_in(parent).map_err(|e| PathDenied::Io {
            input: dest.display().to_string(),
            reason: format!("failed to create temp file in '{}': {e}", parent.display()),
        })?;

        tmp.write_all(bytes).map_err(|e| PathDenied::Io {
            input: dest.display().to_string(),
            reason: format!("failed to write temp file: {e}"),
        })?;
        tmp.as_file().sync_all().map_err(|e| PathDenied::Io {
            input: dest.display().to_string(),
            reason: format!("failed to fsync temp file: {e}"),
        })?;

        if let Some(ref perms) = existing_perms {
            #[cfg(unix)]
            {
                fs::set_permissions(tmp.path(), perms.clone()).map_err(|e| PathDenied::Io {
                    input: dest.display().to_string(),
                    reason: format!("failed to preserve permissions on temp file: {e}"),
                })?;
            }
            #[cfg(not(unix))]
            {
                let _ = fs::set_permissions(tmp.path(), perms.clone());
            }
        }

        // Re-verify parent and destination immediately before `persist`.
        verify_parent_matches_canonical(parent, expected_parent, dest)?;
        if let Ok(meta) = fs::symlink_metadata(dest) {
            if meta.file_type().is_symlink() || is_reparse_point(&meta) {
                return Err(PathDenied::Io {
                    input: dest.display().to_string(),
                    reason: "target became a symlink before persist (TOCTOU guard)".to_string(),
                });
            }
        }

        match tmp.persist(dest) {
            Ok(_) => return Ok(()),
            Err(e) => {
                last_err = Some(e.error.to_string());
                std::thread::sleep(Duration::from_millis(10 * (attempt as u64 + 1)));
            }
        }
    }

    Err(PathDenied::Io {
        input: dest.display().to_string(),
        reason: format!(
            "atomic persist failed after {ATOMIC_WRITE_RETRIES} attempts: {}",
            last_err.unwrap_or_else(|| "unknown error".to_string())
        ),
    })
}

fn verify_parent_ancestors_no_symlink(parent: &Path, dest: &Path) -> Result<(), PathDenied> {
    let mut cur = Some(parent);
    while let Some(dir) = cur {
        match fs::symlink_metadata(dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || is_reparse_point(&meta) {
                    return Err(PathDenied::Io {
                        input: dest.display().to_string(),
                        reason: format!(
                            "refusing symlink ancestor directory '{}' (TOCTOU guard)",
                            dir.display()
                        ),
                    });
                }
                let canon = dunce::canonicalize(dir).map_err(|e| PathDenied::Io {
                    input: dest.display().to_string(),
                    reason: format!("cannot canonicalize ancestor '{}': {e}", dir.display()),
                })?;
                if normalize_for_match(&canon.to_string_lossy())
                    != normalize_for_match(&dir.to_string_lossy())
                {
                    return Err(PathDenied::Io {
                        input: dest.display().to_string(),
                        reason: format!(
                            "ancestor directory '{}' changed canonical target (TOCTOU guard)",
                            dir.display()
                        ),
                    });
                }
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                cur = dir.parent();
            }
            Err(e) => {
                return Err(PathDenied::Io {
                    input: dest.display().to_string(),
                    reason: format!("cannot inspect ancestor '{}': {e}", dir.display()),
                });
            }
        }
    }
    Ok(())
}

fn verify_parent_matches_canonical(
    parent: &Path,
    expected_parent: &Path,
    dest: &Path,
) -> Result<(), PathDenied> {
    let meta = fs::symlink_metadata(parent).map_err(|e| PathDenied::Io {
        input: dest.display().to_string(),
        reason: format!(
            "symlink_metadata failed for parent '{}': {e}",
            parent.display()
        ),
    })?;
    if meta.file_type().is_symlink() || is_reparse_point(&meta) {
        return Err(PathDenied::Io {
            input: dest.display().to_string(),
            reason: format!(
                "refusing symlink parent directory '{}' (TOCTOU guard)",
                parent.display()
            ),
        });
    }
    let canon = dunce::canonicalize(parent).map_err(|e| PathDenied::Io {
        input: dest.display().to_string(),
        reason: format!("cannot canonicalize parent '{}': {e}", parent.display()),
    })?;
    if normalize_for_match(&canon.to_string_lossy())
        != normalize_for_match(&expected_parent.to_string_lossy())
    {
        return Err(PathDenied::Io {
            input: dest.display().to_string(),
            reason: format!(
                "parent directory '{}' swapped after resolve (TOCTOU guard)",
                parent.display()
            ),
        });
    }
    Ok(())
}

fn is_reparse_point(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

fn validate_raw_input(input: &str) -> Result<(), PathDenied> {
    if input.trim().is_empty() {
        return Err(PathDenied::InvalidSyntax {
            input: input.to_string(),
            reason: "path cannot be empty".to_string(),
        });
    }
    if input.len() > MAX_PATH_INPUT_BYTES {
        return Err(PathDenied::InvalidSyntax {
            input: "<oversized path>".to_string(),
            reason: format!("path exceeds {MAX_PATH_INPUT_BYTES} bytes"),
        });
    }
    if input.contains('\0') {
        return Err(PathDenied::InvalidSyntax {
            input: input.replace('\0', "\\0"),
            reason: "path contains NUL byte".to_string(),
        });
    }
    if input.starts_with("\\\\") || input.starts_with("//") {
        return Err(PathDenied::InvalidSyntax {
            input: input.to_string(),
            reason: "UNC or network paths are not allowed".to_string(),
        });
    }
    if let Some(idx) = input.find("://") {
        if idx > 0 {
            return Err(PathDenied::InvalidSyntax {
                input: input.to_string(),
                reason: "URI schemes are not supported as filesystem paths".to_string(),
            });
        }
    }

    // Reject control characters, zero-width characters, and bidi format controls.
    // Note: no Unicode NFC/NFKC normalization crate is linked in `kodai-safety`.
    for ch in input.chars() {
        if ch.is_control()
            || matches!(
                ch,
                '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
            )
        {
            return Err(PathDenied::InvalidSyntax {
                input: input.to_string(),
                reason: "path contains control, zero-width, or bidi format character".to_string(),
            });
        }
    }

    // Drive-relative check: e.g. `C:foo` where char 1 is `:` and char 2 is not `/` or `\`.
    let bytes = input.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        if bytes.len() == 2 || (bytes[2] != b'/' && bytes[2] != b'\\') {
            return Err(PathDenied::InvalidSyntax {
                input: input.to_string(),
                reason: "drive-relative paths (e.g. 'C:foo') are not allowed".to_string(),
            });
        }
        // Any additional ':' after drive prefix is an Alternate Data Stream.
        if input[2..].contains(':') {
            return Err(PathDenied::InvalidSyntax {
                input: input.to_string(),
                reason: "Windows Alternate Data Streams (':stream') are not allowed".to_string(),
            });
        }
    } else if input.contains(':') {
        return Err(PathDenied::InvalidSyntax {
            input: input.to_string(),
            reason: "colon (':') / Alternate Data Stream syntax is not allowed".to_string(),
        });
    }

    for seg in input.split(['/', '\\']) {
        if seg.is_empty() || seg == "." || seg == ".." {
            continue;
        }
        if seg.ends_with(' ') || seg.ends_with('.') {
            return Err(PathDenied::InvalidSyntax {
                input: input.to_string(),
                reason: format!("path segment '{seg}' has trailing dot or space"),
            });
        }
        if is_windows_reserved_name(seg) {
            return Err(PathDenied::InvalidSyntax {
                input: input.to_string(),
                reason: format!("path segment '{seg}' is a reserved OS device name"),
            });
        }
        // Reject Windows 8.3 short-name aliases (e.g. `PROGRA~1`, `ENV~1`) on Windows.
        #[cfg(windows)]
        if is_windows_short_name_alias(seg) {
            return Err(PathDenied::InvalidSyntax {
                input: input.to_string(),
                reason: format!("path segment '{seg}' resembles a Windows 8.3 short-name alias"),
            });
        }
    }

    Ok(())
}

#[cfg(windows)]
fn is_windows_short_name_alias(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or(segment);
    if let Some((prefix, digits)) = stem.rsplit_once('~') {
        !prefix.is_empty() && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
    } else {
        false
    }
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .trim_end_matches([' ', '.']);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "CONIN$"
            | "CONOUT$"
            | "CLOCK$"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn join_candidate(ws: &Workspace, input: &str) -> Result<PathBuf, PathDenied> {
    let p = Path::new(input);
    if p.is_absolute() {
        return Ok(p.to_path_buf());
    }
    let mut joined = ws.root.clone();
    for comp in p.components() {
        match comp {
            Component::Normal(c) => joined.push(c),
            Component::CurDir => {}
            Component::ParentDir => {
                if !joined.pop() {
                    return Err(PathDenied::OutsideWorkspace {
                        input: input.to_string(),
                    });
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(PathDenied::OutsideWorkspace {
                    input: input.to_string(),
                });
            }
        }
    }
    Ok(joined)
}

fn canonicalize_nonexistent(candidate: &Path, input: &str) -> Result<PathBuf, PathDenied> {
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = candidate;
    loop {
        match fs::symlink_metadata(cur) {
            Ok(_) => {
                let mut base = dunce::canonicalize(cur).map_err(|e| PathDenied::Io {
                    input: input.to_string(),
                    reason: format!(
                        "cannot canonicalize ancestor '{}' (or dangling symlink): {e}",
                        cur.display()
                    ),
                })?;
                for seg in tail.into_iter().rev() {
                    base.push(seg);
                }
                return Ok(base);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(PathDenied::Io {
                    input: input.to_string(),
                    reason: format!("cannot inspect ancestor '{}': {e}", cur.display()),
                });
            }
        }
        let name = cur
            .file_name()
            .ok_or_else(|| PathDenied::OutsideWorkspace {
                input: input.to_string(),
            })?;
        tail.push(name.to_os_string());
        cur = cur.parent().ok_or_else(|| PathDenied::OutsideWorkspace {
            input: input.to_string(),
        })?;
    }
}

fn is_within_allowed_roots(canonical: &Path, roots: &[PathBuf]) -> bool {
    let norm_target = normalize_for_match(&canonical.to_string_lossy());
    roots.iter().any(|root| {
        let norm_root = normalize_for_match(&root.to_string_lossy());
        norm_target == norm_root || norm_target.starts_with(&format!("{norm_root}/"))
    })
}

/// Normalize path string for case-insensitive / separator-uniform matching.
fn normalize_for_match(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    let trimmed = replaced.trim_end_matches('/');
    if cfg!(any(target_os = "windows", target_os = "macos")) {
        trimmed.to_lowercase()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn rejects_traversal_nul_schemes_ads_reserved_controls_and_trailing_dots() {
        let dir = TempDir::new().expect("tempdir");
        let ws = Workspace::new(dir.path().to_path_buf()).expect("ws");

        let bad_inputs = [
            "",
            "   ",
            "a\0b.txt",
            "a\nb.txt",
            "a\rb.txt",
            "a\x07b.txt",
            "a\x7fb.txt",
            "file:///etc/passwd",
            "\\\\server\\share\\file",
            "//server/share/file",
            "C:relative.txt",
            "file.txt:ads_stream",
            "CON",
            "CONIN$",
            "CONOUT$",
            "CLOCK$",
            "CON .txt",
            "nul.txt",
            "COM1.log",
            "foo./bar.txt",
            "foo /bar.txt",
            "../outside.txt",
            "a/../../outside.txt",
            "zero\u{200B}width.txt",
        ];

        for bad in bad_inputs {
            let res = resolve(&ws, bad, Access::Read);
            assert!(res.is_err(), "expected '{bad}' to be rejected, got {res:?}");
        }
    }

    #[test]
    fn blocks_protected_paths_and_case_variants() {
        let dir = TempDir::new().expect("tempdir");
        fs::create_dir_all(dir.path().join(".git")).expect("mkdir");
        fs::write(dir.path().join(".git/config"), "x").expect("write");
        fs::write(dir.path().join(".env"), "SECRET=1").expect("write");
        fs::write(dir.path().join("id_ed25519"), "key").expect("write");
        fs::write(dir.path().join("ok.txt"), "hello").expect("write");

        let ws = Workspace::new(dir.path().to_path_buf()).expect("ws");

        assert!(matches!(
            resolve(&ws, ".git/config", Access::Write),
            Err(PathDenied::Protected { .. })
        ));
        assert!(matches!(
            resolve(&ws, ".env", Access::Read),
            Err(PathDenied::Protected { .. })
        ));
        assert!(matches!(
            resolve(&ws, ".ENV", Access::Write),
            Err(PathDenied::Protected { .. })
        ));
        assert!(matches!(
            resolve(&ws, "id_ed25519", Access::Read),
            Err(PathDenied::Protected { .. })
        ));
        assert!(resolve(&ws, "ok.txt", Access::Read).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn blocks_symlink_escape_and_dangling_symlinks() {
        let ws_dir = TempDir::new().expect("ws");
        let outside_dir = TempDir::new().expect("outside");
        fs::write(outside_dir.path().join("secret.txt"), "topsecret").expect("write");

        let link_path = ws_dir.path().join("escape_link");
        std::os::unix::fs::symlink(outside_dir.path(), &link_path).expect("symlink");

        let dangling = ws_dir.path().join("dangling.txt");
        std::os::unix::fs::symlink(outside_dir.path().join("missing.txt"), &dangling)
            .expect("dangling");

        let dangling_dir = ws_dir.path().join("dangling_dir");
        std::os::unix::fs::symlink(outside_dir.path().join("nope_dir"), &dangling_dir)
            .expect("dangling dir");

        let ws = Workspace::new(ws_dir.path().to_path_buf()).expect("ws");
        assert!(matches!(
            resolve(&ws, "escape_link/secret.txt", Access::Read),
            Err(PathDenied::OutsideWorkspace { .. })
        ));
        for access in [Access::Read, Access::Write, Access::Create, Access::Delete] {
            assert!(
                resolve(&ws, "dangling.txt", access).is_err(),
                "dangling symlink must be rejected for {access:?}"
            );
        }
        assert!(resolve(&ws, "dangling_dir/new.txt", Access::Create).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn toctou_guard_detects_symlink_swap_on_open_and_parent_swap_on_atomic_write() {
        let ws_dir = TempDir::new().expect("ws");
        let outside_dir = TempDir::new().expect("outside");
        let target = ws_dir.path().join("data.txt");
        fs::write(&target, "ok").expect("write");
        fs::write(outside_dir.path().join("secret.txt"), "nope").expect("write");

        let ws = Workspace::new(ws_dir.path().to_path_buf()).expect("ws");
        let safe = resolve(&ws, "data.txt", Access::Read).expect("resolve");

        // Swap target with symlink after resolve().
        fs::remove_file(&target).expect("remove");
        std::os::unix::fs::symlink(outside_dir.path().join("secret.txt"), &target)
            .expect("symlink");
        assert!(
            open_verified_read(&safe).is_err(),
            "TOCTOU symlink swap must fail"
        );

        // Parent symlink swap before atomic_write().
        let sub = ws_dir.path().join("sub");
        fs::create_dir_all(&sub).expect("mkdir");
        let safe_sub = resolve(&ws, "sub/out.txt", Access::Create).expect("resolve sub");
        fs::remove_dir_all(&sub).expect("rm sub");
        std::os::unix::fs::symlink(outside_dir.path(), &sub).expect("symlink sub");
        assert!(
            atomic_write(&safe_sub, b"evil").is_err(),
            "parent symlink swap must fail"
        );
        assert!(!outside_dir.path().join("out.txt").exists());
    }

    #[test]
    fn read_before_write_and_external_change_detection_and_eviction_invariance() {
        let dir = TempDir::new().expect("tempdir");
        let file = dir.path().join("main.rs");
        fs::write(&file, "fn a() {}").expect("write");

        let ws = Workspace::new(dir.path().to_path_buf()).expect("ws");
        let safe = resolve(&ws, "main.rs", Access::Write).expect("resolve");

        // Must fail before read.
        assert!(matches!(
            ws.verify_unchanged_for_write(&safe),
            Err(PathDenied::ReadBeforeWrite { .. })
        ));

        // Record created/read.
        let fp = FileFingerprint::from_path(safe.as_path()).expect("fp");
        ws.record_created(&safe, fp.clone());
        assert!(ws.verify_unchanged_for_write(&safe).is_ok());

        // Modify externally -> must detect ExternalChange.
        fs::write(&file, "fn b() {}").expect("external edit");
        assert!(matches!(
            ws.verify_unchanged_for_write(&safe),
            Err(PathDenied::ExternalChange { .. })
        ));

        // Fill past MAX_FINGERPRINTS -> original created entry is evicted cleanly
        // (neither `fp` nor `created` remains, so ReadBeforeWrite is returned).
        for i in 0..=MAX_FINGERPRINTS {
            let synthetic = SafePath {
                inner: dir.path().join(format!("f_{i}.txt")),
                parent_canonical: Some(ws.root.clone()),
            };
            ws.record_read(&synthetic, fp.clone());
        }
        assert!(matches!(
            ws.verify_unchanged_for_write(&safe),
            Err(PathDenied::ReadBeforeWrite { .. })
        ));
    }

    #[test]
    fn atomic_write_persists_content() {
        let dir = TempDir::new().expect("tempdir");
        let ws = Workspace::new(dir.path().to_path_buf()).expect("ws");
        let safe = resolve(&ws, "nested/out.txt", Access::Create).expect("resolve");
        atomic_write_in(&ws, &safe, b"atomic content\n").expect("atomic write");
        assert_eq!(
            fs::read_to_string(safe.as_path()).expect("read"),
            "atomic content\n"
        );
    }

    #[test]
    fn property_resolve_never_escapes_allowed_roots() {
        let dir = TempDir::new().expect("tempdir");
        fs::write(dir.path().join("a.txt"), "1").expect("write");
        let ws = Workspace::new(dir.path().to_path_buf()).expect("ws");
        let canon_root = dunce::canonicalize(dir.path()).expect("canon");

        let tokens = [
            "..", ".", "/", "\\", "a.txt", "b", "c:", ":stream", "\0", "CON", " ", "~1", "file://",
            ".git", ".env",
        ];
        let mut seed: u64 = 0x5eed_c0de_1234_5678;
        for _ in 0..1000 {
            let mut s = String::new();
            let parts = (seed % 6) + 1;
            for _ in 0..parts {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let idx = (seed as usize) % tokens.len();
                s.push_str(tokens[idx]);
            }
            if let Ok(safe) = resolve(&ws, &s, Access::Create) {
                assert!(
                    safe.as_path().starts_with(&canon_root),
                    "escaped root for input '{s}': {}",
                    safe.as_path().display()
                );
            }
        }
    }
}
