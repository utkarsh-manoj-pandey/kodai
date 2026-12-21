//! Managed local inference engine supervisor, GPU backends, hardware detection, and tuning.

#![forbid(unsafe_code)]

pub mod error;
pub mod flags;
pub mod hardware;
pub mod installer;
pub mod kv_cache;
pub mod manifest;
pub mod provider;
pub mod supervisor;
pub mod tune;

pub use error::EngineError;
pub use flags::{EngineFlags, EngineParams, REQUIRED_HELP_FLAGS};
pub use hardware::{
    diagnose_output, is_software_renderer, parse_list_devices, probe_hardware, recommend_backend,
    DeviceInfo, DiagnosticToolResult, GpuDiagnostic, HardwareReport,
};
pub use installer::{
    build_test_tar, check_disk_space, compute_file_sha256, download_with_resume, inspect_tar_bytes,
    inspect_zip_bytes, install_asset, unpack_archive, validate_archive_entry_path,
    verify_file_sha256,
};
pub use kv_cache::{
    IdleUnloader, KvCacheEntry, KvCacheStore, LlamaSlotKvSnapshot, ModelLifecycleState,
    DEFAULT_KV_CACHE_DISK_BYTES,
};
pub use manifest::{
    backend_impl, find_binary_in_dir, find_system_llama_server, ArchiveFormat, BackendCapability,
    BackendKind, CpuBackend, CudaBackend, EngineAsset, EngineBackend, EngineManager,
    EngineManifest, EngineRegistry, HipBackend, InstalledEngine, MetalBackend, ResolvedEngine,
    SyclBackend, VulkanBackend,
};
pub use provider::{
    KvSnapshot, LocalEngineConfig, LocalEngineProvider, NoopKvSnapshot, SnapshotKey,
};
pub use supervisor::{
    allocate_free_loopback_port, generate_api_key, EngineEvent, EngineSupervisor, SupervisorConfig,
};
pub use tune::{benchmark_provider, now_unix_secs, BackendProfile, RankedBackend};
