//! Single source of truth for all Kodai filesystem locations.
//!
//! No other module may call `directories::*` or `dirs::*` directly.

use std::path::{Path, PathBuf};

use thiserror::Error;

/// Errors returned while resolving or creating Kodai directories.
#[derive(Debug, Error)]
pub enum PathError {
    /// Failed to determine OS standard directories.
    #[error(
        "Could not determine standard OS directories.\n\
         Why: the platform user directory lookup returned no home/config root.\n\
         Try: set KODAI_CONFIG_DIR and KODAI_DATA_DIR, or pass --portable."
    )]
    NoStandardDirs,

    /// Portable mode was requested without a resolvable base directory.
    #[error(
        "Could not resolve portable data root.\n\
         Why: {reason}\n\
         Try: pass a writable directory or unset KODAI_PORTABLE."
    )]
    PortableRoot {
        /// Cause of the failure.
        reason: String,
    },

    /// Failed to normalize a path.
    #[error(
        "Could not normalize path '{path}'.\n\
         Why: {source}\n\
         Try: verify the path exists and you have permission to access it."
    )]
    Normalize {
        /// Path that failed normalization.
        path: PathBuf,
        /// Underlying IO error.
        source: std::io::Error,
    },
}

/// Environment variable overrides for directory locations.
#[derive(Debug, Clone, Default)]
pub struct PathEnvOverrides {
    /// `KODAI_CONFIG_DIR`
    pub config_dir: Option<PathBuf>,
    /// `KODAI_DATA_DIR`
    pub data_dir: Option<PathBuf>,
    /// `KODAI_CACHE_DIR`
    pub cache_dir: Option<PathBuf>,
    /// `KODAI_STATE_DIR`
    pub state_dir: Option<PathBuf>,
    /// `KODAI_RUNTIME_DIR`
    pub runtime_dir: Option<PathBuf>,
    /// `KODAI_PORTABLE` (`1` / `true`)
    pub portable: bool,
}

impl PathEnvOverrides {
    /// Read directory overrides from the current process environment.
    #[must_use]
    pub fn from_env() -> Self {
        let non_empty = |key: &str| -> Option<PathBuf> {
            std::env::var_os(key)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let portable = std::env::var("KODAI_PORTABLE")
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);

        Self {
            config_dir: non_empty("KODAI_CONFIG_DIR"),
            data_dir: non_empty("KODAI_DATA_DIR"),
            cache_dir: non_empty("KODAI_CACHE_DIR"),
            state_dir: non_empty("KODAI_STATE_DIR"),
            runtime_dir: non_empty("KODAI_RUNTIME_DIR"),
            portable,
        }
    }
}

/// Options controlling how [`Paths`] are discovered.
#[derive(Debug, Clone, Default)]
pub struct PathOpts {
    /// Optional workspace root (used to locate `.kodai/`).
    pub workspace: Option<PathBuf>,
    /// Force portable mode (`kodai-data/` next to the executable or `portable_root`).
    pub portable: bool,
    /// Optional explicit root for portable mode (primarily for tests).
    pub portable_root: Option<PathBuf>,
    /// Environment overrides.
    pub env_overrides: PathEnvOverrides,
}

/// Resolved directories used across Kodai.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// User configuration directory (e.g. `~/.config/kodai`).
    pub config: PathBuf,
    /// Persistent data directory (models, SQLite index, lessons).
    pub data: PathBuf,
    /// Ephemeral cache directory.
    pub cache: PathBuf,
    /// Logs and runtime state directory.
    pub state: PathBuf,
    /// Ephemeral runtime/socket directory.
    pub runtime: PathBuf,
    /// Per-repository `.kodai/` directory when inside a workspace.
    pub repo_dir: Option<PathBuf>,
    /// Whether portable mode is active.
    pub portable: bool,
}

impl Paths {
    /// Discover all Kodai directories according to OS conventions, portable mode, and env overrides.
    pub fn discover(opts: &PathOpts) -> Result<Self, PathError> {
        let portable = opts.portable || opts.env_overrides.portable;

        let (mut config, mut data, mut cache, mut state, mut runtime) = if portable {
            let root = Self::resolve_portable_root(opts)?;
            let base = root.join("kodai-data");
            (
                base.join("config"),
                base.join("data"),
                base.join("cache"),
                base.join("state"),
                base.join("runtime"),
            )
        } else {
            // Single authorized call to `directories::ProjectDirs::from` in the workspace.
            #[allow(clippy::disallowed_methods)]
            let proj = directories::ProjectDirs::from("dev", "kodai", "kodai")
                .ok_or(PathError::NoStandardDirs)?;

            let config = proj.config_dir().to_path_buf();
            let data = proj.data_local_dir().to_path_buf();
            let cache = proj.cache_dir().to_path_buf();
            let state = proj
                .state_dir()
                .map_or_else(|| data.join("state"), Path::to_path_buf);
            let runtime = proj
                .runtime_dir()
                .map_or_else(|| state.join("run"), Path::to_path_buf);
            (config, data, cache, state, runtime)
        };

        if let Some(p) = &opts.env_overrides.config_dir {
            config = p.clone();
        }
        if let Some(p) = &opts.env_overrides.data_dir {
            data = p.clone();
        }
        if let Some(p) = &opts.env_overrides.cache_dir {
            cache = p.clone();
        }
        if let Some(p) = &opts.env_overrides.state_dir {
            state = p.clone();
        }
        if let Some(p) = &opts.env_overrides.runtime_dir {
            runtime = p.clone();
        }

        let repo_dir = opts.workspace.as_ref().map(|ws| ws.join(".kodai"));

        Ok(Self {
            config,
            data,
            cache,
            state,
            runtime,
            repo_dir,
            portable,
        })
    }

    fn resolve_portable_root(opts: &PathOpts) -> Result<PathBuf, PathError> {
        if let Some(root) = &opts.portable_root {
            return Ok(root.clone());
        }
        let exe = std::env::current_exe().map_err(|e| PathError::PortableRoot {
            reason: format!("could not locate current executable: {e}"),
        })?;
        let parent = exe.parent().ok_or_else(|| PathError::PortableRoot {
            reason: "current executable has no parent directory".to_string(),
        })?;
        Ok(parent.to_path_buf())
    }

    /// Global configuration file path (`<config>/kodai.toml`).
    #[must_use]
    pub fn global_config_file(&self) -> PathBuf {
        self.config.join("kodai.toml")
    }

    /// Project configuration file path (`<workspace>/kodai.toml`).
    #[must_use]
    pub fn project_config_file(workspace: &Path) -> PathBuf {
        workspace.join("kodai.toml")
    }

    /// Default log file path inside the state directory.
    #[must_use]
    pub fn log_file(&self) -> PathBuf {
        self.state.join("kodai.log")
    }

    /// Canonicalize an existing path without Windows `\\?\` verbatim prefixes.
    pub fn canonicalize_clean(path: &Path) -> Result<PathBuf, PathError> {
        dunce::canonicalize(path).map_err(|source| PathError::Normalize {
            path: path.to_path_buf(),
            source,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn env_overrides_take_precedence() {
        let tmp = TempDir::new().expect("tempdir");
        let cfg = tmp.path().join("cfg");
        let dat = tmp.path().join("dat");
        let cac = tmp.path().join("cac");
        let sta = tmp.path().join("sta");
        let run = tmp.path().join("run");

        let opts = PathOpts {
            workspace: Some(tmp.path().to_path_buf()),
            portable: false,
            portable_root: None,
            env_overrides: PathEnvOverrides {
                config_dir: Some(cfg.clone()),
                data_dir: Some(dat.clone()),
                cache_dir: Some(cac.clone()),
                state_dir: Some(sta.clone()),
                runtime_dir: Some(run.clone()),
                portable: false,
            },
        };

        let paths = Paths::discover(&opts).expect("discover paths");
        assert_eq!(paths.config, cfg);
        assert_eq!(paths.data, dat);
        assert_eq!(paths.cache, cac);
        assert_eq!(paths.state, sta);
        assert_eq!(paths.runtime, run);
        assert_eq!(paths.repo_dir, Some(tmp.path().join(".kodai")));
        assert!(!paths.portable);
    }

    #[test]
    fn portable_mode_uses_kodai_data_dir() {
        let tmp = TempDir::new().expect("tempdir");
        let opts = PathOpts {
            workspace: None,
            portable: true,
            portable_root: Some(tmp.path().to_path_buf()),
            env_overrides: PathEnvOverrides::default(),
        };

        let paths = Paths::discover(&opts).expect("discover portable paths");
        let expected_base = tmp.path().join("kodai-data");
        assert!(paths.portable);
        assert_eq!(paths.config, expected_base.join("config"));
        assert_eq!(paths.data, expected_base.join("data"));
        assert_eq!(paths.cache, expected_base.join("cache"));
        assert_eq!(paths.state, expected_base.join("state"));
        assert_eq!(paths.runtime, expected_base.join("runtime"));
    }
}
