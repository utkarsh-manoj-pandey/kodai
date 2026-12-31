//! Model memory math and parameter recommender (`06_local_inference_universal_gpu.md` §6.5).

use serde::{Deserialize, Serialize};

use crate::gguf::GgufMetadata;

/// Estimated runtime memory and recommended engine parameters for a model on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRecommendation {
    /// Recommended context window (`--ctx-size`).
    pub ctx_size: u32,
    /// Recommended GPU layers (`0` = CPU only).
    pub ngl: u32,
    /// Recommended KV cache data type (`f16`, `q8_0`, `q4_0`).
    pub kv_cache_type: String,
    /// Estimated weight footprint in MiB.
    pub estimated_weights_mb: u64,
    /// Estimated KV cache footprint in MiB at `ctx_size` and `kv_cache_type`.
    pub estimated_kv_mb: u64,
    /// Total estimated inference footprint (weights + KV + ~512 MiB runtime overhead) in MiB.
    pub estimated_total_mb: u64,
    /// Whether the model comfortably fits within available RAM + VRAM.
    pub fits_in_memory: bool,
    /// Explanatory notes for the user.
    pub notes: Vec<String>,
}

/// Approximate bits per weight for common quantization labels (§6.5).
#[must_use]
pub fn bits_per_weight(quant: Option<&str>) -> f64 {
    let q = quant.unwrap_or("Q4_K_M").trim().to_ascii_uppercase();
    if q.contains("F32") {
        32.0
    } else if q.contains("F16") || q.contains("BF16") {
        16.0
    } else if q.contains("Q8") {
        8.5
    } else if q.contains("F8_E4M3") || q.contains("FP8") {
        8.0
    } else if q.contains("Q6") {
        6.56
    } else if q.contains("Q5_0") || q.contains("Q5_1") || q.contains("Q5") {
        5.5
    } else if q.contains("Q4_K_M") || q.contains("Q4_K_S") || q.contains("Q4_1") {
        4.8
    } else if q.contains("IQ4_NL") || q.contains("Q4_0") || q.contains("IQ4") {
        4.5
    } else if q.contains("IQ3") || q.contains("Q3") {
        3.5
    } else if q.contains("Q2") || q.contains("IQ2") {
        2.6
    } else if q.contains("TQ2") {
        2.1
    } else if q.contains("IQ1") || q.contains("TQ1") {
        1.7
    } else {
        4.8
    }
}

/// Bytes per KV cache element for a KV cache quantization type.
#[must_use]
pub fn kv_bytes_per_element(kv_type: &str) -> f64 {
    match kv_type.trim().to_ascii_lowercase().as_str() {
        "f32" => 4.0,
        "f16" | "bf16" => 2.0,
        "f8_e4m3" => 1.0,
        "q8_0" => 1.06,
        "q5_0" | "q5_1" => 0.69,
        "q4_0" | "q4_1" | "iq4_nl" => 0.56,
        _ => 2.0,
    }
}

/// Estimate model weight memory in bytes (`params * bits_per_weight / 8`, or actual `file_size_bytes`).
#[must_use]
pub fn estimate_weights_bytes(
    file_size_bytes: Option<u64>,
    params_billions: Option<f64>,
    quant: Option<&str>,
) -> u64 {
    if let Some(sz) = file_size_bytes.filter(|&s| s > 0) {
        return sz;
    }
    let params = params_billions.unwrap_or(7.0).max(0.1) * 1_000_000_000.0;
    let bpw = bits_per_weight(quant);
    ((params * bpw) / 8.0).ceil() as u64
}

/// Estimate KV cache memory in bytes:
/// `2 * n_layers * n_kv_heads * head_dim * n_ctx * bytes_per_element`.
#[must_use]
pub fn estimate_kv_cache_bytes(
    n_layers: u32,
    n_kv_heads: u32,
    head_dim: u32,
    n_ctx: u32,
    kv_type: &str,
) -> u64 {
    let bpe = kv_bytes_per_element(kv_type);
    let total = 2.0
        * f64::from(n_layers)
        * f64::from(n_kv_heads)
        * f64::from(head_dim)
        * f64::from(n_ctx)
        * bpe;
    total.ceil() as u64
}

/// Compute recommended `(ctx_size, ngl, kv_cache_type)` given host RAM, GPU VRAM, and GGUF metadata.
///
/// Defaults `unified_memory` to `true` only on Apple Silicon (`macos/aarch64`) so discrete
/// GPUs with VRAM >= system RAM (e.g., 16 GiB RAM + RTX 4090) are not misclassified.
/// For Linux/Windows APUs with shared memory, call [`recommend_with_topology`] with `unified_memory = true`.
#[must_use]
pub fn recommend(
    sys_ram_total_mb: u64,
    sys_ram_avail_mb: u64,
    vram_free_mb: Option<u64>,
    meta: &GgufMetadata,
) -> ModelRecommendation {
    let unified = cfg!(all(target_os = "macos", target_arch = "aarch64"));
    recommend_with_topology(
        sys_ram_total_mb,
        sys_ram_avail_mb,
        vram_free_mb,
        meta,
        unified,
    )
}

/// Variant of [`recommend`] with explicit `unified_memory` flag for APUs and Apple Silicon.
#[must_use]
pub fn recommend_with_topology(
    sys_ram_total_mb: u64,
    sys_ram_avail_mb: u64,
    vram_free_mb: Option<u64>,
    meta: &GgufMetadata,
    unified_memory: bool,
) -> ModelRecommendation {
    let weights_bytes =
        estimate_weights_bytes(Some(meta.size_bytes), None, meta.quant_label.as_deref());
    let weights_mb = weights_bytes.div_ceil(1024 * 1024);

    let n_layers = meta.block_count.unwrap_or(32).max(1);
    let n_kv_heads = meta.head_count_kv.or(meta.head_count).unwrap_or(8).max(1);
    let head_dim = meta.head_dim.unwrap_or(128).max(32);
    let max_model_ctx = meta.context_length.filter(|&c| c > 0).unwrap_or(32_768);
    let min_ctx = 2048_u32.min(max_model_ctx);

    // Choose baseline context + KV type based on available memory (avoiding double-counting unified pools).
    let combined_avail_mb = if unified_memory {
        sys_ram_avail_mb
    } else {
        sys_ram_avail_mb.saturating_add(vram_free_mb.unwrap_or(0))
    };
    let effective_budget_mb = if unified_memory {
        sys_ram_avail_mb
    } else {
        vram_free_mb.unwrap_or(0).max(sys_ram_avail_mb)
    };
    let (target_ctx, kv_type) = if sys_ram_total_mb <= 5 * 1024 && vram_free_mb.unwrap_or(0) == 0 {
        (4096_u32, "q8_0")
    } else if effective_budget_mb <= 9 * 1024 {
        (8192_u32, "q8_0")
    } else if effective_budget_mb <= 18 * 1024 {
        (16_384_u32, "q8_0")
    } else {
        (32_768_u32, "f16")
    };

    let mut ctx_size = target_ctx.min(max_model_ctx);
    let mut kv_type_str = kv_type.to_string();

    // Shrink ctx / quantize KV further if needed to fit within 85% of available memory.
    let overhead_mb = 512_u64;
    let soft_limit_mb = (combined_avail_mb as f64 * 0.85) as u64;
    let mut kv_mb = estimate_kv_cache_bytes(n_layers, n_kv_heads, head_dim, ctx_size, &kv_type_str)
        .div_ceil(1024 * 1024);

    if weights_mb + kv_mb + overhead_mb > soft_limit_mb && kv_type_str == "f16" {
        kv_type_str = "q8_0".to_string();
        kv_mb = estimate_kv_cache_bytes(n_layers, n_kv_heads, head_dim, ctx_size, &kv_type_str)
            .div_ceil(1024 * 1024);
    }
    while ctx_size > min_ctx && weights_mb + kv_mb + overhead_mb > soft_limit_mb {
        ctx_size = (ctx_size / 2).max(min_ctx);
        kv_mb = estimate_kv_cache_bytes(n_layers, n_kv_heads, head_dim, ctx_size, &kv_type_str)
            .div_ceil(1024 * 1024);
    }
    if weights_mb + kv_mb + overhead_mb > soft_limit_mb && kv_type_str != "q4_0" {
        kv_type_str = "q4_0".to_string();
        kv_mb = estimate_kv_cache_bytes(n_layers, n_kv_heads, head_dim, ctx_size, &kv_type_str)
            .div_ceil(1024 * 1024);
    }

    // Compute GPU layer offload (`ngl`) keeping >= 10% VRAM headroom.
    let ngl = match vram_free_mb {
        Some(vram) if vram > 512 => {
            let usable_vram = (vram as f64 * 0.90) as u64;
            let total_needed_for_gpu = weights_mb + kv_mb;
            if usable_vram >= total_needed_for_gpu {
                n_layers
            } else if usable_vram > kv_mb + 256 {
                let avail_for_weights = usable_vram - kv_mb;
                let ratio = (avail_for_weights as f64 / weights_mb.max(1) as f64).clamp(0.0, 1.0);
                ((f64::from(n_layers) * ratio).floor() as u32).min(n_layers)
            } else {
                0
            }
        }
        _ => 0,
    };

    let estimated_total_mb = weights_mb + kv_mb + overhead_mb;
    let total_capacity_mb = if unified_memory {
        sys_ram_avail_mb
    } else {
        sys_ram_avail_mb
            + if ngl > 0 {
                vram_free_mb.unwrap_or(0)
            } else {
                0
            }
    };
    let fits_in_memory = estimated_total_mb <= total_capacity_mb;

    let mut notes = Vec::new();
    if ngl == 0 {
        notes.push("Running on CPU (no GPU VRAM available for layer offload).".to_string());
    } else if ngl < n_layers {
        notes.push(format!(
            "Partial GPU offload: {ngl}/{n_layers} layers fit in VRAM with 10% safety margin."
        ));
    } else {
        notes.push(format!(
            "Full GPU offload: all {n_layers} layers fit in VRAM."
        ));
    }
    if !fits_in_memory {
        notes.push(
            "Warning: estimated memory exceeds available RAM/VRAM; consider a smaller quantization."
                .to_string(),
        );
    }

    ModelRecommendation {
        ctx_size,
        ngl,
        kv_cache_type: kv_type_str,
        estimated_weights_mb: weights_mb,
        estimated_kv_mb: kv_mb,
        estimated_total_mb,
        fits_in_memory,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kv_cache_math_matches_known_7b_qwen_dimensions() {
        // Qwen2.5-7B: 28 layers, 4 KV heads, head_dim 128, 8192 ctx, f16 (2 bytes)
        // 2 * 28 * 4 * 128 * 8192 * 2 = 469,762,048 bytes (~448 MiB)
        let bytes = estimate_kv_cache_bytes(28, 4, 128, 8192, "f16");
        assert_eq!(bytes, 469_762_048);

        // q8_0 shrinks KV cache roughly by half
        let q8 = estimate_kv_cache_bytes(28, 4, 128, 8192, "q8_0");
        assert!(q8 < bytes / 2 + 20_000_000);
    }

    #[test]
    fn recommender_chooses_partial_offload_and_safe_ctx() {
        let meta = GgufMetadata {
            version: 3,
            tensor_count: 200,
            architecture: Some("qwen2".into()),
            name: Some("qwen-7b-q4".into()),
            file_type: Some(15),
            quant_label: Some("Q4_K_M".into()),
            context_length: Some(32_768),
            block_count: Some(28),
            head_count: Some(28),
            head_count_kv: Some(4),
            embedding_length: Some(3584),
            head_dim: Some(128),
            chat_template: None,
            size_bytes: 4_500 * 1024 * 1024, // 4.5 GiB
        };

        // 16 GiB RAM, 4 GiB VRAM -> partial offload, fits in memory
        let rec = recommend(16 * 1024, 12 * 1024, Some(4096), &meta);
        assert!(rec.fits_in_memory);
        assert!(rec.ngl > 0 && rec.ngl < 28);
        assert!(rec.ctx_size >= 4096);

        // 32 GiB RAM, 24 GiB VRAM -> full offload
        let rec_big = recommend(32 * 1024, 24 * 1024, Some(24 * 1024), &meta);
        assert_eq!(rec_big.ngl, 28);
        assert!(rec_big.fits_in_memory);

        // Unified memory (Apple Silicon 8 GiB total, 4 GiB avail) must NOT double-count RAM+VRAM
        let rec_uni = recommend_with_topology(8 * 1024, 4 * 1024, Some(4 * 1024), &meta, true);
        assert!(!rec_uni.fits_in_memory);
        assert_eq!(rec_uni.kv_cache_type, "q4_0");

        // 16 GiB RAM + 24 GiB discrete GPU must NOT be misclassified as unified memory.
        let rec_discrete =
            recommend_with_topology(16 * 1024, 12 * 1024, Some(24 * 1024), &meta, false);
        assert!(rec_discrete.fits_in_memory);
        assert_eq!(rec_discrete.ngl, 28);

        // Model with advertised ctx_length < 2048 must not be inflated to 2048.
        let mut small_ctx_meta = meta;
        small_ctx_meta.context_length = Some(1024);
        let rec_small = recommend_with_topology(
            32 * 1024,
            24 * 1024,
            Some(24 * 1024),
            &small_ctx_meta,
            false,
        );
        assert_eq!(rec_small.ctx_size, 1024);
    }
}
