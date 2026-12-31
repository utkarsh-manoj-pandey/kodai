//! Bounded pure-Rust GGUF v1/v2/v3 header and metadata parser.
//!
//! Never trusts untrusted file lengths or counts: every string, array, KV count,
//! and total header read is strictly capped to prevent OOM on corrupt/malicious files.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::ModelError;

/// GGUF magic bytes (`"GGUF"`).
const GGUF_MAGIC: [u8; 4] = *b"GGUF";
/// Maximum metadata KV pairs accepted in a header.
pub const MAX_KV_ENTRIES: u64 = 16_384;
/// Maximum single string length accepted (1 MiB).
pub const MAX_STRING_BYTES: u64 = 1024 * 1024;
/// Maximum array length accepted while skipping/reading metadata (accommodates 128k-256k tokenizers).
pub const MAX_ARRAY_LEN: u64 = 1_048_576;
/// Maximum total header bytes consumed before stopping/failing (64 MiB).
pub const MAX_HEADER_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum nested array depth.
const MAX_ARRAY_DEPTH: u8 = 8;

/// Extracted metadata from a GGUF header (no tensor weights loaded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GgufMetadata {
    /// GGUF format version (`1..=3`).
    pub version: u32,
    /// Number of tensors declared in the file.
    pub tensor_count: u64,
    /// Model architecture (`llama`, `qwen2`, `phi3`, etc.).
    pub architecture: Option<String>,
    /// Human-readable model name (`general.name`).
    pub name: Option<String>,
    /// Quantization / file type enum (`general.file_type`).
    pub file_type: Option<u32>,
    /// Friendly quantization label (e.g. `Q4_K_M`).
    pub quant_label: Option<String>,
    /// Advertised context window (`{arch}.context_length`).
    pub context_length: Option<u32>,
    /// Transformer block / layer count (`{arch}.block_count`).
    pub block_count: Option<u32>,
    /// Attention head count (`{arch}.attention.head_count`).
    pub head_count: Option<u32>,
    /// KV attention head count (`{arch}.attention.head_count_kv`).
    pub head_count_kv: Option<u32>,
    /// Embedding hidden dimension (`{arch}.embedding_length`).
    pub embedding_length: Option<u32>,
    /// Per-head key dimension (`{arch}.attention.key_length` or derived).
    pub head_dim: Option<u32>,
    /// Embedded Jinja chat template (`tokenizer.chat_template`).
    pub chat_template: Option<String>,
    /// File size in bytes when read from disk (0 for raw slice parsing).
    pub size_bytes: u64,
}

#[derive(Debug, Clone)]
enum ScalarValue {
    U32(u32),
    U64(u64),
    I32(i32),
    Str(String),
    Other,
}

struct BoundedReader<'a, R: Read> {
    inner: &'a mut R,
    bytes_read: u64,
    path: &'a Path,
}

impl<'a, R: Read> BoundedReader<'a, R> {
    fn new(inner: &'a mut R, path: &'a Path) -> Self {
        Self {
            inner,
            bytes_read: 0,
            path,
        }
    }

    fn read_exact_bounded(&mut self, buf: &mut [u8]) -> Result<(), ModelError> {
        let next = self.bytes_read.saturating_add(buf.len() as u64);
        if next > MAX_HEADER_BYTES {
            return Err(ModelError::CorruptGguf {
                path: self.path.to_path_buf(),
                reason: format!("header exceeded {MAX_HEADER_BYTES} byte safety cap"),
            });
        }
        self.inner
            .read_exact(buf)
            .map_err(|err| ModelError::CorruptGguf {
                path: self.path.to_path_buf(),
                reason: format!("unexpected EOF or IO error: {err}"),
            })?;
        self.bytes_read = next;
        Ok(())
    }

    fn skip_exact_bounded(&mut self, mut len: u64) -> Result<(), ModelError> {
        let next = self.bytes_read.saturating_add(len);
        if next > MAX_HEADER_BYTES {
            return Err(ModelError::CorruptGguf {
                path: self.path.to_path_buf(),
                reason: format!("header skip exceeded {MAX_HEADER_BYTES} byte safety cap"),
            });
        }
        let mut scratch = [0_u8; 4096];
        while len > 0 {
            let take = (len as usize).min(scratch.len());
            self.read_exact_bounded(&mut scratch[..take])?;
            len -= take as u64;
        }
        Ok(())
    }

    fn read_u8(&mut self) -> Result<u8, ModelError> {
        let mut b = [0_u8; 1];
        self.read_exact_bounded(&mut b)?;
        Ok(b[0])
    }

    fn read_u16(&mut self) -> Result<u16, ModelError> {
        let mut b = [0_u8; 2];
        self.read_exact_bounded(&mut b)?;
        Ok(u16::from_le_bytes(b))
    }

    fn read_u32(&mut self) -> Result<u32, ModelError> {
        let mut b = [0_u8; 4];
        self.read_exact_bounded(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    fn read_i32(&mut self) -> Result<i32, ModelError> {
        let mut b = [0_u8; 4];
        self.read_exact_bounded(&mut b)?;
        Ok(i32::from_le_bytes(b))
    }

    fn read_u64(&mut self) -> Result<u64, ModelError> {
        let mut b = [0_u8; 8];
        self.read_exact_bounded(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    fn read_count(&mut self, version: u32) -> Result<u64, ModelError> {
        if version == 1 {
            Ok(u64::from(self.read_u32()?))
        } else {
            self.read_u64()
        }
    }

    fn read_gguf_string(&mut self, version: u32) -> Result<String, ModelError> {
        let len = self.read_count(version)?;
        if len > MAX_STRING_BYTES {
            return Err(ModelError::CorruptGguf {
                path: self.path.to_path_buf(),
                reason: format!("GGUF string length {len} exceeds {MAX_STRING_BYTES} byte cap"),
            });
        }
        if self.bytes_read.saturating_add(len) > MAX_HEADER_BYTES {
            return Err(ModelError::CorruptGguf {
                path: self.path.to_path_buf(),
                reason: format!(
                    "GGUF string of {len} bytes would exceed {MAX_HEADER_BYTES} byte header cap"
                ),
            });
        }
        let mut buf = vec![0_u8; len as usize];
        self.read_exact_bounded(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }

    fn skip_gguf_string(&mut self, version: u32) -> Result<(), ModelError> {
        let len = self.read_count(version)?;
        if len > MAX_STRING_BYTES {
            return Err(ModelError::CorruptGguf {
                path: self.path.to_path_buf(),
                reason: format!("GGUF string length {len} exceeds {MAX_STRING_BYTES} byte cap"),
            });
        }
        self.skip_exact_bounded(len)
    }

    fn read_or_skip_value(
        &mut self,
        vtype: u32,
        version: u32,
        keep_scalar: bool,
        depth: u8,
    ) -> Result<ScalarValue, ModelError> {
        if depth > MAX_ARRAY_DEPTH {
            return Err(ModelError::CorruptGguf {
                path: self.path.to_path_buf(),
                reason: "nested GGUF array depth exceeded limit".to_string(),
            });
        }
        match vtype {
            // UINT8, INT8, BOOL
            0 | 1 | 7 => {
                let _ = self.read_u8()?;
                Ok(ScalarValue::Other)
            }
            // UINT16, INT16
            2 | 3 => {
                let _ = self.read_u16()?;
                Ok(ScalarValue::Other)
            }
            // UINT32
            4 => Ok(ScalarValue::U32(self.read_u32()?)),
            // INT32
            5 => Ok(ScalarValue::I32(self.read_i32()?)),
            // FLOAT32
            6 => {
                let _ = self.read_u32()?;
                Ok(ScalarValue::Other)
            }
            // STRING
            8 => {
                if keep_scalar {
                    Ok(ScalarValue::Str(self.read_gguf_string(version)?))
                } else {
                    self.skip_gguf_string(version)?;
                    Ok(ScalarValue::Other)
                }
            }
            // ARRAY
            9 => {
                let elem_type = self.read_u32()?;
                let len = self.read_count(version)?;
                if len > MAX_ARRAY_LEN {
                    return Err(ModelError::CorruptGguf {
                        path: self.path.to_path_buf(),
                        reason: format!("GGUF array length {len} exceeds {MAX_ARRAY_LEN} limit"),
                    });
                }
                for _ in 0..len {
                    self.read_or_skip_value(elem_type, version, false, depth + 1)?;
                }
                Ok(ScalarValue::Other)
            }
            // UINT64
            10 => Ok(ScalarValue::U64(self.read_u64()?)),
            // INT64, FLOAT64
            11 | 12 => {
                let _ = self.read_u64()?;
                Ok(ScalarValue::Other)
            }
            other => Err(ModelError::CorruptGguf {
                path: self.path.to_path_buf(),
                reason: format!("unknown GGUF metadata value type {other}"),
            }),
        }
    }
}

/// Parse GGUF metadata from an on-disk regular `.gguf` file without reading tensor weights.
pub fn parse_gguf_file(path: &Path) -> Result<GgufMetadata, ModelError> {
    let file = File::open(path).map_err(|source| ModelError::Io {
        op: "open GGUF file",
        source,
    })?;
    let meta_fs = file.metadata().map_err(|source| ModelError::Io {
        op: "stat GGUF file",
        source,
    })?;
    if !meta_fs.is_file() {
        return Err(ModelError::CorruptGguf {
            path: path.to_path_buf(),
            reason: "target path is not a regular file (refusing FIFO/device/directory)"
                .to_string(),
        });
    }
    let size_bytes = meta_fs.len();
    let mut reader = BufReader::with_capacity(32 * 1024, file);
    let mut meta = parse_gguf_reader(&mut reader, path)?;
    meta.size_bytes = size_bytes;
    Ok(meta)
}

/// Parse GGUF metadata from any [`Read`] stream with strict bounds.
pub fn parse_gguf_reader<R: Read>(
    stream: &mut R,
    path_label: &Path,
) -> Result<GgufMetadata, ModelError> {
    let mut r = BoundedReader::new(stream, path_label);

    let mut magic = [0_u8; 4];
    r.read_exact_bounded(&mut magic)?;
    if magic != GGUF_MAGIC {
        return Err(ModelError::CorruptGguf {
            path: path_label.to_path_buf(),
            reason: format!("missing GGUF magic bytes (found {magic:?})"),
        });
    }

    let version = r.read_u32()?;
    if !(1..=3).contains(&version) {
        return Err(ModelError::CorruptGguf {
            path: path_label.to_path_buf(),
            reason: format!("unsupported GGUF version {version}"),
        });
    }

    let tensor_count = r.read_count(version)?;
    let kv_count = r.read_count(version)?;
    if kv_count > MAX_KV_ENTRIES {
        return Err(ModelError::CorruptGguf {
            path: path_label.to_path_buf(),
            reason: format!("GGUF metadata KV count {kv_count} exceeds {MAX_KV_ENTRIES}"),
        });
    }

    let mut kvs: BTreeMap<String, ScalarValue> = BTreeMap::new();
    for _ in 0..kv_count {
        let key = r.read_gguf_string(version)?;
        let vtype = r.read_u32()?;
        let interesting = key == "general.architecture"
            || key == "general.name"
            || key == "general.file_type"
            || key == "tokenizer.chat_template"
            || key.ends_with(".context_length")
            || key.ends_with(".block_count")
            || key.ends_with(".attention.head_count")
            || key.ends_with(".attention.head_count_kv")
            || key.ends_with(".attention.key_length")
            || key.ends_with(".embedding_length");
        let val = r.read_or_skip_value(vtype, version, interesting, 0)?;
        if interesting {
            kvs.insert(key, val);
        }
    }

    let architecture = get_str(&kvs, "general.architecture");
    let prefix = architecture.as_deref().unwrap_or("llama");
    let file_type = get_u32(&kvs, "general.file_type");
    let quant_label = file_type.and_then(file_type_to_quant).map(str::to_string);
    let context_length = get_u32(&kvs, &format!("{prefix}.context_length"));
    let block_count = get_u32(&kvs, &format!("{prefix}.block_count"));
    let head_count = get_u32(&kvs, &format!("{prefix}.attention.head_count"));
    let head_count_kv = get_u32(&kvs, &format!("{prefix}.attention.head_count_kv"));
    let embedding_length = get_u32(&kvs, &format!("{prefix}.embedding_length"));
    let head_dim = get_u32(&kvs, &format!("{prefix}.attention.key_length")).or_else(|| {
        match (embedding_length, head_count) {
            (Some(emb), Some(heads)) if heads > 0 => Some(emb / heads),
            _ => None,
        }
    });

    Ok(GgufMetadata {
        version,
        tensor_count,
        architecture,
        name: get_str(&kvs, "general.name"),
        file_type,
        quant_label,
        context_length,
        block_count,
        head_count,
        head_count_kv,
        embedding_length,
        head_dim,
        chat_template: get_str(&kvs, "tokenizer.chat_template"),
        size_bytes: 0,
    })
}

fn get_str(kvs: &BTreeMap<String, ScalarValue>, key: &str) -> Option<String> {
    match kvs.get(key) {
        Some(ScalarValue::Str(s)) => Some(s.clone()),
        _ => None,
    }
}

fn get_u32(kvs: &BTreeMap<String, ScalarValue>, key: &str) -> Option<u32> {
    match kvs.get(key) {
        Some(ScalarValue::U32(n)) => Some(*n),
        Some(ScalarValue::U64(n)) => u32::try_from(*n).ok(),
        Some(ScalarValue::I32(n)) if *n >= 0 => Some(*n as u32),
        _ => None,
    }
}

/// Map standard `llama_ftype` integer values to human-readable quantization names.
#[must_use]
pub const fn file_type_to_quant(ft: u32) -> Option<&'static str> {
    match ft {
        0 => Some("F32"),
        1 => Some("F16"),
        2 => Some("Q4_0"),
        3 => Some("Q4_1"),
        7 => Some("Q8_0"),
        8 => Some("Q5_0"),
        9 => Some("Q5_1"),
        10 => Some("Q2_K"),
        11 => Some("Q3_K_S"),
        12 => Some("Q3_K_M"),
        13 => Some("Q3_K_L"),
        14 => Some("Q4_K_S"),
        15 => Some("Q4_K_M"),
        16 => Some("Q5_K_S"),
        17 => Some("Q5_K_M"),
        18 => Some("Q6_K"),
        19 => Some("IQ2_XXS"),
        20 => Some("IQ2_XS"),
        22 => Some("IQ3_XXS"),
        24 => Some("IQ1_S"),
        25 => Some("IQ4_NL"),
        26 => Some("IQ3_S"),
        27 => Some("IQ3_M"),
        28 => Some("IQ2_S"),
        29 => Some("IQ2_M"),
        30 => Some("IQ4_XS"),
        32 => Some("BF16"),
        _ => None,
    }
}

/// Construct a minimal valid GGUF v3 header buffer (for tests and synthetic fixtures).
// Test fixture builder taking explicit GGUF header metadata fields.
#[allow(clippy::too_many_arguments)]
pub fn build_synthetic_gguf_v3(
    arch: &str,
    name: &str,
    file_type: u32,
    ctx_len: u32,
    blocks: u32,
    heads: u32,
    kv_heads: u32,
    emb: u32,
    chat_template: Option<&str>,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&GGUF_MAGIC);
    out.extend_from_slice(&3_u32.to_le_bytes()); // version 3
    out.extend_from_slice(&0_u64.to_le_bytes()); // tensor_count

    let mut entries: Vec<(String, u32, Vec<u8>)> = vec![
        ("general.architecture".to_string(), 8, encode_gguf_str(arch)),
        ("general.name".to_string(), 8, encode_gguf_str(name)),
        (
            "general.file_type".to_string(),
            4,
            file_type.to_le_bytes().to_vec(),
        ),
        (
            format!("{arch}.context_length"),
            4,
            ctx_len.to_le_bytes().to_vec(),
        ),
        (
            format!("{arch}.block_count"),
            4,
            blocks.to_le_bytes().to_vec(),
        ),
        (
            format!("{arch}.attention.head_count"),
            4,
            heads.to_le_bytes().to_vec(),
        ),
        (
            format!("{arch}.attention.head_count_kv"),
            4,
            kv_heads.to_le_bytes().to_vec(),
        ),
        (
            format!("{arch}.embedding_length"),
            4,
            emb.to_le_bytes().to_vec(),
        ),
    ];
    if let Some(tpl) = chat_template {
        entries.push((
            "tokenizer.chat_template".to_string(),
            8,
            encode_gguf_str(tpl),
        ));
    }

    out.extend_from_slice(&(entries.len() as u64).to_le_bytes());
    for (k, vtype, vbytes) in entries {
        out.extend_from_slice(&encode_gguf_str(&k));
        out.extend_from_slice(&vtype.to_le_bytes());
        out.extend_from_slice(&vbytes);
    }
    out
}

fn encode_gguf_str(s: &str) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + s.len());
    v.extend_from_slice(&(s.len() as u64).to_le_bytes());
    v.extend_from_slice(s.as_bytes());
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn parses_synthetic_gguf_v3_header() {
        let bytes = build_synthetic_gguf_v3(
            "qwen2",
            "Qwen2.5-Coder-7B-Instruct",
            15, // Q4_K_M
            32_768,
            28,
            28,
            4,
            3584,
            Some("{% for m in messages %}{{ m.content }}{% endfor %}"),
        );
        let mut cursor = Cursor::new(&bytes);
        let meta = parse_gguf_reader(&mut cursor, Path::new("qwen.gguf")).expect("parse gguf");
        assert_eq!(meta.version, 3);
        assert_eq!(meta.architecture.as_deref(), Some("qwen2"));
        assert_eq!(meta.quant_label.as_deref(), Some("Q4_K_M"));
        assert_eq!(meta.context_length, Some(32_768));
        assert_eq!(meta.block_count, Some(28));
        assert_eq!(meta.head_count, Some(28));
        assert_eq!(meta.head_count_kv, Some(4));
        assert_eq!(meta.head_dim, Some(128));
        assert!(meta.chat_template.is_some());
    }

    #[test]
    fn rejects_corrupt_truncated_and_oversized_gguf_inputs() {
        // Bad magic
        let mut c1 = Cursor::new(b"NOPE\x03\0\0\0");
        assert!(parse_gguf_reader(&mut c1, Path::new("bad.gguf")).is_err());

        // Unsupported version
        let mut c2 = Cursor::new(b"GGUF\x63\0\0\0");
        assert!(parse_gguf_reader(&mut c2, Path::new("v99.gguf")).is_err());

        // Oversized KV count (10_000_000) -> rejected immediately before looping/allocating
        let mut huge_kv = Vec::new();
        huge_kv.extend_from_slice(b"GGUF");
        huge_kv.extend_from_slice(&3_u32.to_le_bytes());
        huge_kv.extend_from_slice(&0_u64.to_le_bytes());
        huge_kv.extend_from_slice(&10_000_000_u64.to_le_bytes());
        let mut c3 = Cursor::new(&huge_kv);
        assert!(parse_gguf_reader(&mut c3, Path::new("huge_kv.gguf")).is_err());

        // Oversized string length (2 GiB) -> rejected without allocating
        let mut huge_str = Vec::new();
        huge_str.extend_from_slice(b"GGUF");
        huge_str.extend_from_slice(&3_u32.to_le_bytes());
        huge_str.extend_from_slice(&0_u64.to_le_bytes());
        huge_str.extend_from_slice(&1_u64.to_le_bytes());
        huge_str.extend_from_slice(&(2_u64 * 1024 * 1024 * 1024).to_le_bytes());
        let mut c4 = Cursor::new(&huge_str);
        assert!(parse_gguf_reader(&mut c4, Path::new("huge_str.gguf")).is_err());

        // Truncated valid header
        let valid = build_synthetic_gguf_v3("llama", "m", 15, 8192, 32, 32, 8, 4096, None);
        let mut c5 = Cursor::new(&valid[..valid.len() / 2]);
        assert!(parse_gguf_reader(&mut c5, Path::new("trunc.gguf")).is_err());
    }

    #[test]
    fn skips_large_tokenizer_array_above_152k_and_checks_header_cap_before_alloc() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&GGUF_MAGIC);
        buf.extend_from_slice(&3_u32.to_le_bytes());
        buf.extend_from_slice(&0_u64.to_le_bytes()); // tensor_count
        buf.extend_from_slice(&2_u64.to_le_bytes()); // kv_count
                                                     // Entry 1: tokenizer array with 152_064 UINT8 tokens (Qwen2.5 vocab scale).
        buf.extend_from_slice(&encode_gguf_str("tokenizer.ggml.token_type"));
        buf.extend_from_slice(&9_u32.to_le_bytes()); // ARRAY
        buf.extend_from_slice(&0_u32.to_le_bytes()); // UINT8
        buf.extend_from_slice(&152_064_u64.to_le_bytes());
        buf.resize(buf.len() + 152_064, 0);
        // Entry 2: general.architecture
        buf.extend_from_slice(&encode_gguf_str("general.architecture"));
        buf.extend_from_slice(&8_u32.to_le_bytes());
        buf.extend_from_slice(&encode_gguf_str("qwen2"));

        let mut cursor = Cursor::new(&buf);
        let meta = parse_gguf_reader(&mut cursor, Path::new("qwen152k.gguf")).expect("parse 152k");
        assert_eq!(meta.architecture.as_deref(), Some("qwen2"));

        // Pre-allocation header-cap check: bytes_read near limit rejects string before alloc.
        let str_len_hdr = 100_u64.to_le_bytes();
        let mut c = Cursor::new(&str_len_hdr[..]);
        let mut br = BoundedReader::new(&mut c, Path::new("cap.gguf"));
        br.bytes_read = MAX_HEADER_BYTES - 10;
        assert!(br.read_gguf_string(3).is_err());
    }
}
