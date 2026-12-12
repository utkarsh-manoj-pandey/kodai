//! Model registry (`kodai.db`), bounded GGUF parser, memory recommender, and downloader.

#![forbid(unsafe_code)]

pub mod error;
pub mod gguf;
pub mod memory;
pub mod pull;
pub mod registry;

pub use error::ModelError;
pub use gguf::{
    build_synthetic_gguf_v3, file_type_to_quant, parse_gguf_file, parse_gguf_reader, GgufMetadata,
    MAX_ARRAY_LEN, MAX_HEADER_BYTES, MAX_KV_ENTRIES, MAX_STRING_BYTES,
};
pub use memory::{
    bits_per_weight, estimate_kv_cache_bytes, estimate_weights_bytes, kv_bytes_per_element,
    recommend, ModelRecommendation,
};
pub use pull::{
    check_disk_space, compute_file_sha256, parse_pull_target, preflight_pull, pull_model,
    resolve_hf_download, DownloadPreflight, PullTarget,
};
pub use registry::{now_unix_secs, ModelRecord, ModelRegistry};
