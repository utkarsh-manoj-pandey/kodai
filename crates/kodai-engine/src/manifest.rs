//! Engine manifest, backend capabilities, and local engine installation registry.

use std::fmt;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::Url;
use serde::{Deserialize, Serialize};

use crate::error::EngineError;

/// Maximum bytes read from JSON configuration/manifest/profile files (4 MiB).
pub(crate) const MAX_CONFIG_FILE_BYTES: u64 = 4 * 1024 * 1024;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Embedded manifest mapping `(engine_version, os, arch, backend)` to release assets.
pub const EMBEDDED_MANIFEST_JSON: &str = include_str!("../assets/engines.json");

/// Supported inference backend kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendKind {
    /// CPU fallback (always available).
    Cpu,
    /// Vulkan universal GPU acceleration.
    Vulkan,
    /// Apple Metal native acceleration.
    Metal,
    /// NVIDIA CUDA native acceleration (full integration in M10).
    Cuda,
    /// AMD ROCm/HIP native acceleration (full integration in M10).
    Hip,
    /// Intel SYCL/oneAPI acceleration (full integration in M10).
    Sycl,
}

impl BackendKind {
    /// Lowercase canonical string name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Vulkan => "vulkan",
            Self::Metal => "metal",
            Self::Cuda => "cuda",
            Self::Hip => "hip",
            Self::Sycl => "sycl",
        }
    }

    /// Return all known backend kinds in deterministic order.
    #[must_use]
    pub const fn all() -> [Self; 6] {
        [
            Self::Cuda,
            Self::Hip,
            Self::Metal,
            Self::Sycl,
            Self::Vulkan,
            Self::Cpu,
        ]
    }
}

impl fmt::Display for BackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BackendKind {
    type Err = EngineError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "cpu" => Ok(Self::Cpu),
            "vulkan" => Ok(Self::Vulkan),
            "metal" => Ok(Self::Metal),
            "cuda" => Ok(Self::Cuda),
            "hip" | "rocm" => Ok(Self::Hip),
            "sycl" => Ok(Self::Sycl),
            other => Err(EngineError::UnsupportedBackend {
                backend: other.to_string(),
                reason: "unknown backend identifier".to_string(),
                hint: "valid backends are: cpu, vulkan, metal, cuda, hip, sycl.".to_string(),
            }),
        }
    }
}

/// Honest capability status for an [`EngineBackend`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BackendCapability {
    /// Supported and enabled in this build on this OS.
    Supported,
    /// Manifest-listed but not yet integrated in this milestone build.
    UnsupportedInBuild {
        /// Explanation.
        reason: String,
    },
    /// Not applicable to the current OS.
    UnavailableOnOs {
        /// Explanation.
        reason: String,
    },
}

impl BackendCapability {
    /// Returns `true` when the backend is enabled in this build on the current OS.
    #[must_use]
    pub const fn is_supported(&self) -> bool {
        matches!(self, Self::Supported)
    }
}

/// Trait extension helpers live directly on [`EngineBackend`].
/// Backend descriptor trait implemented for each [`BackendKind`].
pub trait EngineBackend: Send + Sync {
    /// Kind identifier.
    fn kind(&self) -> BackendKind;
    /// Capability on the current OS and Kodai build.
    fn capability(&self, os: &str) -> BackendCapability;
    /// Capability for a specific `(os, arch)` pair.
    fn capability_for(&self, os: &str, _arch: &str) -> BackendCapability {
        self.capability(os)
    }
    /// Optional `--device` flag override when running CPU-only on a GPU-capable build.
    fn default_device_arg(&self) -> Option<&'static str>;
}

/// CPU backend (always supported everywhere).
#[derive(Debug, Default)]
pub struct CpuBackend;
impl EngineBackend for CpuBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Cpu
    }
    fn capability(&self, _os: &str) -> BackendCapability {
        BackendCapability::Supported
    }
    fn default_device_arg(&self) -> Option<&'static str> {
        Some("none")
    }
}

/// Vulkan backend (supported on Linux and Windows).
#[derive(Debug, Default)]
pub struct VulkanBackend;
impl EngineBackend for VulkanBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Vulkan
    }
    fn capability(&self, os: &str) -> BackendCapability {
        if os == "macos" {
            BackendCapability::UnavailableOnOs {
                reason: "Vulkan is not native on macOS; use Metal or CPU.".to_string(),
            }
        } else {
            BackendCapability::Supported
        }
    }
    fn default_device_arg(&self) -> Option<&'static str> {
        None
    }
}

/// Apple Metal backend (supported on Apple Silicon macOS).
#[derive(Debug, Default)]
pub struct MetalBackend;
impl EngineBackend for MetalBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Metal
    }
    fn capability(&self, os: &str) -> BackendCapability {
        if os != "macos" {
            return BackendCapability::UnavailableOnOs {
                reason: "Metal is only available on macOS.".to_string(),
            };
        }
        if cfg!(all(target_os = "macos", not(target_arch = "aarch64"))) {
            return BackendCapability::UnsupportedInBuild {
                reason: format!(
                    "No prebuilt Metal engine asset is available for macos/{}; use CPU.",
                    std::env::consts::ARCH
                ),
            };
        }
        BackendCapability::Supported
    }
    fn capability_for(&self, os: &str, arch: &str) -> BackendCapability {
        if os != "macos" {
            BackendCapability::UnavailableOnOs {
                reason: "Metal is only available on macOS.".to_string(),
            }
        } else if arch == "aarch64" {
            BackendCapability::Supported
        } else {
            BackendCapability::UnsupportedInBuild {
                reason: format!(
                    "No prebuilt Metal engine asset is available for macos/{arch}; use CPU."
                ),
            }
        }
    }
    fn default_device_arg(&self) -> Option<&'static str> {
        None
    }
}

/// Stub for CUDA backend (scheduled for M10).
#[derive(Debug, Default)]
pub struct CudaBackend;
impl EngineBackend for CudaBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Cuda
    }
    fn capability(&self, os: &str) -> BackendCapability {
        if os == "macos" {
            BackendCapability::UnavailableOnOs {
                reason: "CUDA is not supported on modern macOS.".to_string(),
            }
        } else {
            BackendCapability::UnsupportedInBuild {
                reason:
                    "CUDA backend management is not yet supported in this build (arrives in M10)."
                        .to_string(),
            }
        }
    }
    fn default_device_arg(&self) -> Option<&'static str> {
        None
    }
}

/// Stub for AMD ROCm/HIP backend (scheduled for M10).
#[derive(Debug, Default)]
pub struct HipBackend;
impl EngineBackend for HipBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Hip
    }
    fn capability(&self, os: &str) -> BackendCapability {
        if os == "macos" {
            BackendCapability::UnavailableOnOs {
                reason: "ROCm/HIP is not supported on macOS.".to_string(),
            }
        } else {
            BackendCapability::UnsupportedInBuild {
                reason: "ROCm/HIP backend management is not yet supported in this build (arrives in M10).".to_string(),
            }
        }
    }
    fn default_device_arg(&self) -> Option<&'static str> {
        None
    }
}

/// Stub for Intel SYCL backend (scheduled for M10).
#[derive(Debug, Default)]
pub struct SyclBackend;
impl EngineBackend for SyclBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Sycl
    }
    fn capability(&self, os: &str) -> BackendCapability {
        if os == "macos" {
            BackendCapability::UnavailableOnOs {
                reason: "SYCL is not supported on macOS.".to_string(),
            }
        } else {
            BackendCapability::UnsupportedInBuild {
                reason:
                    "SYCL backend management is not yet supported in this build (arrives in M10)."
                        .to_string(),
            }
        }
    }
    fn default_device_arg(&self) -> Option<&'static str> {
        None
    }
}

/// Return the [`EngineBackend`] implementation for `kind`.
#[must_use]
pub fn backend_impl(kind: BackendKind) -> Box<dyn EngineBackend> {
    match kind {
        BackendKind::Cpu => Box::new(CpuBackend),
        BackendKind::Vulkan => Box::new(VulkanBackend),
        BackendKind::Metal => Box::new(MetalBackend),
        BackendKind::Cuda => Box::new(CudaBackend),
        BackendKind::Hip => Box::new(HipBackend),
        BackendKind::Sycl => Box::new(SyclBackend),
    }
}

/// Archive compression/container format for engine downloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveFormat {
    /// Gzipped tar archive (`.tar.gz`).
    TarGz,
    /// Uncompressed tar archive (`.tar`).
    Tar,
    /// ZIP archive (`.zip`).
    Zip,
}

/// Single release asset entry in [`EngineManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineAsset {
    /// Pinned engine version tag (e.g. `b12110`).
    pub engine_version: String,
    /// Target OS (`linux`, `macos`, `windows`).
    pub os: String,
    /// Target architecture (`x86_64`, `aarch64`).
    pub arch: String,
    /// Target backend.
    pub backend: BackendKind,
    /// Download URL.
    pub url: String,
    /// Expected lowercase hex SHA-256 checksum (or `"pending-release-pin"`).
    pub sha256: String,
    /// Expected archive byte size (0 if unknown).
    pub size_bytes: u64,
    /// Archive format.
    pub archive_format: ArchiveFormat,
    /// Expected binary filenames inside the unpacked directory.
    pub binaries: Vec<String>,
}

/// Embedded or user-overridden engine release manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineManifest {
    /// Pinned llama.cpp version identifier.
    pub pinned_version: String,
    /// Available release assets.
    pub assets: Vec<EngineAsset>,
}

impl EngineManifest {
    /// Load the embedded `engines.json` manifest or override from `KODAI_ENGINE_MANIFEST`.
    pub fn load_default() -> Result<Self, EngineError> {
        if let Ok(path) = std::env::var("KODAI_ENGINE_MANIFEST") {
            let trimmed = path.trim();
            if !trimmed.is_empty() {
                let raw = read_file_to_string_capped(
                    Path::new(trimmed),
                    MAX_CONFIG_FILE_BYTES,
                    "read KODAI_ENGINE_MANIFEST",
                )?;
                return Self::from_json_str(&raw);
            }
        }
        Self::from_json_str(EMBEDDED_MANIFEST_JSON)
    }

    /// Parse and validate a manifest from JSON text.
    pub fn from_json_str(raw: &str) -> Result<Self, EngineError> {
        let parsed: Self =
            serde_json::from_str(raw).map_err(|err| EngineError::ManifestInvalid {
                reason: err.to_string(),
            })?;
        parsed.validate()?;
        Ok(parsed)
    }

    /// Validate manifest fields (`pinned_version`, `engine_version`, `url`, `binaries`).
    pub fn validate(&self) -> Result<(), EngineError> {
        validate_version_tag(&self.pinned_version).map_err(|reason| {
            EngineError::ManifestInvalid {
                reason: format!("invalid pinned_version '{}': {reason}", self.pinned_version),
            }
        })?;
        for asset in &self.assets {
            validate_version_tag(&asset.engine_version).map_err(|reason| {
                EngineError::ManifestInvalid {
                    reason: format!(
                        "invalid asset engine_version '{}': {reason}",
                        asset.engine_version
                    ),
                }
            })?;
            validate_download_url(&asset.url).map_err(|reason| EngineError::ManifestInvalid {
                reason: format!("invalid asset url '{}': {reason}", asset.url),
            })?;
            for bin in &asset.binaries {
                validate_binary_name(bin).map_err(|reason| EngineError::ManifestInvalid {
                    reason: format!("invalid asset binary entry '{bin}': {reason}"),
                })?;
            }
        }
        Ok(())
    }

    /// Find an asset matching `(os, arch, backend)` (defaults to `pinned_version`).
    #[must_use]
    pub fn find_asset(&self, os: &str, arch: &str, backend: BackendKind) -> Option<&EngineAsset> {
        self.assets.iter().find(|a| {
            a.engine_version == self.pinned_version
                && a.os == os
                && a.arch == arch
                && a.backend == backend
        })
    }
}

/// Record of an installed engine stored in `<data>/engines/registry.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledEngine {
    /// Engine version tag.
    pub version: String,
    /// Backend kind.
    pub backend: BackendKind,
    /// Installation directory (`<data>/engines/<version>/<backend>`).
    pub install_dir: PathBuf,
    /// Path to `llama-server` binary.
    pub server_binary: PathBuf,
    /// SHA-256 of the downloaded archive (or `"local"`).
    pub sha256: String,
}

/// Persisted installed-engine registry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineRegistry {
    /// Currently selected active backend.
    pub active_backend: Option<BackendKind>,
    /// Currently selected active version.
    pub active_version: Option<String>,
    /// All installed engine builds.
    pub installed: Vec<InstalledEngine>,
}

/// Resolution result for locating an executable `llama-server`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedEngine {
    /// Path to `llama-server` executable.
    pub binary: PathBuf,
    /// Backend kind.
    pub backend: BackendKind,
    /// Engine version label.
    pub version: String,
    /// Whether this came from Kodai's managed store (`true`) or system PATH (`false`).
    pub managed: bool,
}

/// Manages `<data>/engines/` layout, registry persistence, and active backend selection.
#[derive(Debug, Clone)]
pub struct EngineManager {
    data_dir: PathBuf,
    cache_dir: PathBuf,
}

impl EngineManager {
    /// Create a manager rooted at Kodai's `data` and `cache` directories.
    #[must_use]
    pub fn new(data_dir: impl Into<PathBuf>, cache_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            cache_dir: cache_dir.into(),
        }
    }

    /// Root directory for managed engines (`<data>/engines`).
    #[must_use]
    pub fn engines_dir(&self) -> PathBuf {
        self.data_dir.join("engines")
    }

    /// Directory for a specific `(version, backend)` (`<data>/engines/<version>/<backend>`).
    #[must_use]
    pub fn engine_install_dir(&self, version: &str, backend: BackendKind) -> PathBuf {
        self.engines_dir().join(version).join(backend.as_str())
    }

    /// Models directory (`<data>/models`).
    #[must_use]
    pub fn models_dir(&self) -> PathBuf {
        self.data_dir.join("models")
    }

    /// KV cache snapshot directory (`<cache>/kv`).
    #[must_use]
    pub fn kv_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("kv")
    }

    /// Registry file path (`<data>/engines/registry.json`).
    #[must_use]
    pub fn registry_path(&self) -> PathBuf {
        self.engines_dir().join("registry.json")
    }

    /// Load the local engine registry (returns empty default if missing).
    pub fn load_registry(&self) -> Result<EngineRegistry, EngineError> {
        let path = self.registry_path();
        if !path.exists() {
            return Ok(EngineRegistry::default());
        }
        let raw = read_file_to_string_capped(&path, MAX_CONFIG_FILE_BYTES, "read engine registry")?;
        serde_json::from_str(&raw).map_err(|err| EngineError::ManifestInvalid {
            reason: format!("corrupt engine registry '{}': {err}", path.display()),
        })
    }

    /// Save the local engine registry atomically with a unique temp file and `sync_all`.
    pub fn save_registry(&self, reg: &EngineRegistry) -> Result<(), EngineError> {
        let dir = self.engines_dir();
        std::fs::create_dir_all(&dir).map_err(|source| EngineError::Io {
            op: "create engines directory",
            source,
        })?;
        let path = self.registry_path();
        let data =
            serde_json::to_string_pretty(reg).map_err(|err| EngineError::ManifestInvalid {
                reason: format!("serialize registry: {err}"),
            })?;
        atomic_write_file(&path, data.as_bytes(), "write engine registry")
    }

    /// Record an installed engine and optionally mark it active if none is active yet.
    pub fn register_installed(
        &self,
        entry: InstalledEngine,
    ) -> Result<EngineRegistry, EngineError> {
        let mut reg = self.load_registry()?;
        reg.installed
            .retain(|e| !(e.version == entry.version && e.backend == entry.backend));
        let version = entry.version.clone();
        let backend = entry.backend;
        reg.installed.push(entry);
        if reg.active_backend.is_none() {
            reg.active_backend = Some(backend);
            reg.active_version = Some(version);
        }
        self.save_registry(&reg)?;
        Ok(reg)
    }

    /// Set the active backend (must be installed and supported in this build).
    pub fn use_backend(&self, backend: BackendKind) -> Result<InstalledEngine, EngineError> {
        let cap =
            backend_impl(backend).capability_for(std::env::consts::OS, std::env::consts::ARCH);
        match cap {
            BackendCapability::Supported => {}
            BackendCapability::UnsupportedInBuild { reason }
            | BackendCapability::UnavailableOnOs { reason } => {
                return Err(EngineError::UnsupportedBackend {
                    backend: backend.to_string(),
                    reason,
                    hint:
                        "choose `cpu`, `vulkan` (Linux/Windows), or `metal` (Apple Silicon macOS)."
                            .to_string(),
                });
            }
        }

        let mut reg = self.load_registry()?;
        let found = reg
            .installed
            .iter()
            .find(|e| e.backend == backend && e.server_binary.is_file())
            .cloned()
            .ok_or_else(|| EngineError::UnsupportedBackend {
                backend: backend.to_string(),
                reason: format!("backend '{backend}' is not installed"),
                hint: format!("run `kodai engine install {backend}` first."),
            })?;

        reg.active_backend = Some(found.backend);
        reg.active_version = Some(found.version.clone());
        self.save_registry(&reg)?;
        Ok(found)
    }

    /// Remove an installed backend (all versions or specific version).
    pub fn remove_backend(
        &self,
        backend: BackendKind,
        version: Option<&str>,
    ) -> Result<usize, EngineError> {
        let mut reg = self.load_registry()?;
        let before = reg.installed.len();
        let mut removed_dirs = Vec::new();
        reg.installed.retain(|e| {
            let matches =
                e.backend == backend && (version.is_none() || version == Some(e.version.as_str()));
            if matches {
                removed_dirs.push(e.install_dir.clone());
            }
            !matches
        });
        let removed_count = before - reg.installed.len();

        let engines_dir = self.engines_dir();
        let canon_engines = if engines_dir.exists() {
            Some(
                std::fs::canonicalize(&engines_dir).map_err(|source| EngineError::Io {
                    op: "canonicalize engines directory",
                    source,
                })?,
            )
        } else {
            None
        };

        // Validate every directory is strictly confined within `<data>/engines` before deleting.
        let mut dirs_to_delete = Vec::new();
        for dir in removed_dirs {
            if dir.symlink_metadata().is_ok() {
                let canon_root =
                    canon_engines
                        .as_ref()
                        .ok_or_else(|| EngineError::ManifestInvalid {
                            reason: format!(
                                "refused to delete '{}' because engines directory does not exist",
                                dir.display()
                            ),
                        })?;
                let canon_dir = std::fs::canonicalize(&dir).map_err(|source| EngineError::Io {
                    op: "canonicalize engine install directory",
                    source,
                })?;
                if !canon_dir.starts_with(canon_root) || canon_dir == *canon_root {
                    return Err(EngineError::ManifestInvalid {
                        reason: format!(
                            "refused to delete '{}' outside managed engines directory '{}'",
                            dir.display(),
                            canon_root.display()
                        ),
                    });
                }
                dirs_to_delete.push(canon_dir);
            }
        }
        for dir in dirs_to_delete {
            std::fs::remove_dir_all(&dir).map_err(|source| EngineError::Io {
                op: "remove engine directory",
                source,
            })?;
        }
        if reg.active_backend == Some(backend)
            && !reg.installed.iter().any(|e| e.backend == backend)
        {
            let next_active = reg.installed.iter().find(|e| is_entry_usable(e));
            reg.active_backend = next_active.map(|e| e.backend);
            reg.active_version = next_active.map(|e| e.version.clone());
        }
        self.save_registry(&reg)?;
        Ok(removed_count)
    }

    /// Resolve the best available `llama-server` executable:
    /// 1. Explicit installed managed engine matching `preferred_backend` (or active backend).
    /// 2. Any installed supported managed engine.
    /// 3. System `llama-server` on `PATH` (only if `allow_system_fallback` is true).
    pub fn resolve_engine(
        &self,
        preferred_backend: Option<BackendKind>,
        allow_system_fallback: bool,
    ) -> Result<ResolvedEngine, EngineError> {
        let reg = self.load_registry()?;
        if let Some(pref) = preferred_backend {
            if let Some(found) = reg
                .installed
                .iter()
                .find(|e| e.backend == pref && is_entry_usable(e))
            {
                return Ok(ResolvedEngine {
                    binary: found.server_binary.clone(),
                    backend: found.backend,
                    version: found.version.clone(),
                    managed: true,
                });
            }
        }
        if let Some(active) = reg.active_backend {
            if let Some(found) = reg
                .installed
                .iter()
                .find(|e| e.backend == active && is_entry_usable(e))
            {
                return Ok(ResolvedEngine {
                    binary: found.server_binary.clone(),
                    backend: found.backend,
                    version: found.version.clone(),
                    managed: true,
                });
            }
        }
        if let Some(any) = reg.installed.iter().find(|e| is_entry_usable(e)) {
            return Ok(ResolvedEngine {
                binary: any.server_binary.clone(),
                backend: any.backend,
                version: any.version.clone(),
                managed: true,
            });
        }
        if allow_system_fallback {
            if let Some(sys_bin) = find_system_llama_server() {
                return Ok(ResolvedEngine {
                    binary: sys_bin,
                    backend: preferred_backend.unwrap_or(BackendKind::Cpu),
                    version: "system".to_string(),
                    managed: false,
                });
            }
        }
        Err(EngineError::EngineNotFound)
    }
}

fn is_entry_usable(entry: &InstalledEngine) -> bool {
    backend_impl(entry.backend)
        .capability_for(std::env::consts::OS, std::env::consts::ARCH)
        .is_supported()
        && entry.server_binary.is_file()
}

/// Locate `llama-server` on `PATH` if installed and executable on the system.
#[must_use]
pub fn find_system_llama_server() -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "llama-server.exe"
    } else {
        "llama-server"
    };
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(exe_name);
        if let Ok(meta) = std::fs::metadata(&candidate) {
            if meta.is_file() && is_executable(&meta) {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> bool {
    true
}

const MAX_FIND_BINARY_DEPTH: usize = 8;

/// Find the expected server binary name inside an unpacked directory (without following
/// directory symlinks, bounded to depth 8).
#[must_use]
pub fn find_binary_in_dir(root: &Path, candidates: &[String]) -> Option<PathBuf> {
    find_binary_in_dir_bounded(root, candidates, 0)
}

fn find_binary_in_dir_bounded(root: &Path, candidates: &[String], depth: usize) -> Option<PathBuf> {
    for name in candidates {
        let direct = root.join(name);
        if direct.is_file() {
            return Some(direct);
        }
    }
    if depth >= MAX_FIND_BINARY_DEPTH {
        return None;
    }
    // Some release archives nest files inside a single top-level `build/bin/` or `llama-bXXXX/` folder.
    let Ok(entries) = std::fs::read_dir(root) else {
        return None;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            if let Some(found) = find_binary_in_dir_bounded(&entry.path(), candidates, depth + 1) {
                return Some(found);
            }
        }
    }
    None
}

/// Validate an engine version tag (`[A-Za-z0-9._-]+`, rejecting `.`/`..`/path separators).
pub(crate) fn validate_version_tag(ver: &str) -> Result<(), String> {
    if ver.is_empty() || ver == "." || ver == ".." {
        return Err("version tag must be non-empty and not '.' or '..'".to_string());
    }
    if !ver
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("version tag may only contain [A-Za-z0-9._-]".to_string());
    }
    Ok(())
}

/// Validate a binary entry name is a single `Component::Normal` filename.
pub(crate) fn validate_binary_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', '\0', ':'])
        || name.chars().any(char::is_control)
    {
        return Err("must be a single safe filename".to_string());
    }
    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err("must contain exactly one normal path component".to_string()),
    }
}

/// True if `host` refers to the local loopback interface.
pub(crate) fn is_loopback_host(host: &str) -> bool {
    let trimmed = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if trimmed == "localhost" {
        return true;
    }
    trimmed.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// True if `ip` is private, loopback, link-local, CGNAT, multicast, unspecified, or reserved.
pub(crate) fn is_disallowed_redirect_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let oct = v4.octets();
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.is_multicast()
                || oct[0] == 0
                || (oct[0] == 100 && (64..=127).contains(&oct[1]))
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_disallowed_redirect_ip(IpAddr::V4(mapped));
            }
            let segs = v6.segments();
            let unique_local = (segs[0] & 0xfe00) == 0xfc00;
            let link_local = (segs[0] & 0xffc0) == 0xfe80;
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || unique_local
                || link_local
        }
    }
}

/// True if `host` is localhost, `.localhost`, or a disallowed private/loopback IP literal.
pub(crate) fn is_disallowed_redirect_host(host: &str) -> bool {
    let trimmed = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if trimmed == "localhost" || trimmed.ends_with(".localhost") {
        return true;
    }
    trimmed
        .parse::<IpAddr>()
        .is_ok_and(is_disallowed_redirect_ip)
}

/// Validate a download URL: requires `https://` unless the host is loopback HTTP.
/// Returns `Ok(is_loopback)`.
pub(crate) fn validate_download_url(raw: &str) -> Result<bool, String> {
    let parsed = Url::parse(raw).map_err(|e| format!("invalid URL: {e}"))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| "URL must include a host".to_string())?;
    let loopback = is_loopback_host(host);
    match parsed.scheme() {
        "https" => Ok(loopback),
        "http" if loopback => Ok(true),
        "http" => Err("plain HTTP is only allowed for loopback hosts; use https://".to_string()),
        other => Err(format!("unsupported URL scheme '{other}' (expected https)")),
    }
}

/// Verify a local sidecar URL uses `http`/`https` and targets a loopback host only.
pub(crate) fn validate_loopback_url(raw: &str) -> Result<(), String> {
    let parsed = Url::parse(raw).map_err(|e| format!("invalid URL: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "unsupported sidecar URL scheme '{}' (expected http/https)",
            parsed.scheme()
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "sidecar URL must include a host".to_string())?;
    if !is_loopback_host(host) {
        return Err(format!(
            "refused to attach local API key to non-loopback host '{host}'"
        ));
    }
    Ok(())
}

/// Read a regular file into a `String`, refusing files exceeding `max_bytes`.
pub(crate) fn read_file_to_string_capped(
    path: &Path,
    max_bytes: u64,
    op: &'static str,
) -> Result<String, EngineError> {
    let file = std::fs::File::open(path).map_err(|source| EngineError::Io { op, source })?;
    let meta = file
        .metadata()
        .map_err(|source| EngineError::Io { op, source })?;
    if !meta.is_file() {
        return Err(EngineError::ManifestInvalid {
            reason: format!("'{}' is not a regular file", path.display()),
        });
    }
    if meta.len() > max_bytes {
        return Err(EngineError::ManifestInvalid {
            reason: format!(
                "'{}' exceeds maximum allowed size of {max_bytes} bytes",
                path.display()
            ),
        });
    }
    let mut out = String::new();
    let read = file
        .take(max_bytes.saturating_add(1))
        .read_to_string(&mut out)
        .map_err(|source| EngineError::Io { op, source })?;
    if read as u64 > max_bytes {
        return Err(EngineError::ManifestInvalid {
            reason: format!(
                "'{}' grew beyond maximum allowed size of {max_bytes} bytes",
                path.display()
            ),
        });
    }
    Ok(out)
}

/// Atomically write `data` to `path` via a unique temp file + `sync_all` + rename.
pub(crate) fn atomic_write_file(
    path: &Path,
    data: &[u8],
    op: &'static str,
) -> Result<(), EngineError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(
        ".{file_name}.{}.{nanos}.{seq}.tmp",
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|source| EngineError::Io { op, source })?;
    if let Err(source) = file.write_all(data).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(EngineError::Io { op, source });
    }
    drop(file);
    if let Err(source) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(EngineError::Io { op, source });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn embedded_manifest_parses_and_covers_tier1_platforms() {
        let manifest = EngineManifest::load_default().expect("embedded manifest");
        assert_eq!(manifest.pinned_version, "b12110");
        assert!(manifest
            .find_asset("linux", "x86_64", BackendKind::Cpu)
            .is_some());
        assert!(manifest
            .find_asset("linux", "x86_64", BackendKind::Vulkan)
            .is_some());
        assert!(manifest
            .find_asset("macos", "aarch64", BackendKind::Metal)
            .is_some());
        assert!(manifest
            .find_asset("windows", "x86_64", BackendKind::Vulkan)
            .is_some());
        // M10 backends may be listed in manifest while returning UnsupportedInBuild
        assert!(manifest
            .find_asset("linux", "x86_64", BackendKind::Cuda)
            .is_some());
        assert!(!backend_impl(BackendKind::Cuda)
            .capability("linux")
            .is_supported());
        assert!(backend_impl(BackendKind::Cpu)
            .capability("linux")
            .is_supported());
    }

    #[test]
    fn registry_register_use_and_remove_round_trip() {
        let tmp = TempDir::new().expect("tempdir");
        let mgr = EngineManager::new(tmp.path().join("data"), tmp.path().join("cache"));
        let dir = mgr.engine_install_dir("b12110", BackendKind::Cpu);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let bin = dir.join("llama-server");
        std::fs::write(&bin, b"fake").expect("write bin");

        let reg = mgr
            .register_installed(InstalledEngine {
                version: "b12110".to_string(),
                backend: BackendKind::Cpu,
                install_dir: dir.clone(),
                server_binary: bin.clone(),
                sha256: "abc".to_string(),
            })
            .expect("register");
        assert_eq!(reg.active_backend, Some(BackendKind::Cpu));

        let resolved = mgr.resolve_engine(None, false).expect("resolve");
        assert_eq!(resolved.binary, bin);
        assert!(resolved.managed);

        let removed = mgr.remove_backend(BackendKind::Cpu, None).expect("remove");
        assert_eq!(removed, 1);
        assert!(!dir.exists());
    }

    #[test]
    fn manifest_validation_rejects_bad_version_url_and_binaries() {
        let bad_ver = r#"{"pinned_version":"../evil","assets":[]}"#;
        assert!(EngineManifest::from_json_str(bad_ver).is_err());

        let bad_url = r#"{
            "pinned_version":"b1",
            "assets":[{
                "engine_version":"b1","os":"linux","arch":"x86_64","backend":"cpu",
                "url":"http://example.com/e.tar.gz","sha256":"pending-release-pin",
                "size_bytes":0,"archive_format":"tar_gz","binaries":["llama-server"]
            }]
        }"#;
        assert!(EngineManifest::from_json_str(bad_url).is_err());

        let bad_bin = r#"{
            "pinned_version":"b1",
            "assets":[{
                "engine_version":"b1","os":"linux","arch":"x86_64","backend":"cpu",
                "url":"https://example.com/e.tar.gz","sha256":"pending-release-pin",
                "size_bytes":0,"archive_format":"tar_gz","binaries":["../llama-server"]
            }]
        }"#;
        assert!(EngineManifest::from_json_str(bad_bin).is_err());

        // Loopback HTTP is permitted for tests.
        let ok_loopback = r#"{
            "pinned_version":"b1",
            "assets":[{
                "engine_version":"b1","os":"linux","arch":"x86_64","backend":"cpu",
                "url":"http://127.0.0.1:8080/e.tar.gz","sha256":"pending-release-pin",
                "size_bytes":0,"archive_format":"tar_gz","binaries":["llama-server"]
            }]
        }"#;
        assert!(EngineManifest::from_json_str(ok_loopback).is_ok());

        // Intel macOS reports UnsupportedInBuild for Metal.
        assert!(!backend_impl(BackendKind::Metal)
            .capability_for("macos", "x86_64")
            .is_supported());
        assert!(backend_impl(BackendKind::Metal)
            .capability_for("macos", "aarch64")
            .is_supported());
    }

    #[test]
    fn remove_backend_refuses_escape_outside_engines_dir() {
        let tmp = TempDir::new().expect("tempdir");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).expect("mkdir outside");
        let sentinel = outside.join("keep.txt");
        std::fs::write(&sentinel, b"do not delete").expect("write");

        let mgr = EngineManager::new(tmp.path().join("data"), tmp.path().join("cache"));
        std::fs::create_dir_all(mgr.engines_dir()).expect("mkdir engines");
        let reg = EngineRegistry {
            active_backend: Some(BackendKind::Cpu),
            active_version: Some("b1".into()),
            installed: vec![InstalledEngine {
                version: "b1".into(),
                backend: BackendKind::Cpu,
                install_dir: outside.clone(),
                server_binary: sentinel.clone(),
                sha256: "abc".into(),
            }],
        };
        mgr.save_registry(&reg).expect("save");
        assert!(mgr.remove_backend(BackendKind::Cpu, None).is_err());
        assert!(sentinel.exists());
    }
}
