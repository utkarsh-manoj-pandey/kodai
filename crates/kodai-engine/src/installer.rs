//! Streaming engine asset downloader (with HTTP Range resume), SHA-256 verifier,
//! and zip-slip-hardened archive unpacker.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use reqwest::header::{CONTENT_RANGE, ETAG, IF_RANGE, RANGE};
use reqwest::redirect::Policy;
use sha2::{Digest, Sha256};
use sysinfo::Disks;
use tokio::io::AsyncWriteExt;
use tracing::warn;

use crate::error::EngineError;
use crate::hardware::run_cmd_bounded_timeout;
use crate::manifest::{
    find_binary_in_dir, is_disallowed_redirect_host, is_loopback_host, validate_download_url,
    ArchiveFormat, EngineAsset, EngineManager, InstalledEngine,
};

/// Maximum bytes read into memory per streaming SHA-256 / file-copy chunk.
const IO_CHUNK_BYTES: usize = 64 * 1024;

/// Maximum archive size inspected fully in RAM before falling back to listing command (4 MiB).
const MAX_ZIP_INSPECT_BYTES: usize = 4 * 1024 * 1024;
/// Maximum output bytes captured from archive listing commands (16 MiB).
const MAX_LISTING_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
/// Timeout for archive listing commands.
const LISTING_TIMEOUT: Duration = Duration::from_secs(30);
/// Hard cap for streaming download when `expected_bytes == 0` (2 GiB).
const MAX_UNKNOWN_DOWNLOAD_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Idle timeout between streaming download chunks.
const DOWNLOAD_CHUNK_TIMEOUT: Duration = Duration::from_secs(60);

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Validate a single archive entry path against zip-slip / traversal / absolute / ADS / reserved names.
pub fn validate_archive_entry_path(raw: &str, archive: &Path) -> Result<PathBuf, EngineError> {
    if raw.is_empty() {
        return Err(EngineError::UnsafeArchiveEntry {
            archive: archive.to_path_buf(),
            entry: raw.to_string(),
            reason: "empty entry path".to_string(),
        });
    }
    if raw.contains('\0') || raw.chars().any(char::is_control) {
        return Err(EngineError::UnsafeArchiveEntry {
            archive: archive.to_path_buf(),
            entry: raw.to_string(),
            reason: "control or NUL character in entry path".to_string(),
        });
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(EngineError::UnsafeArchiveEntry {
            archive: archive.to_path_buf(),
            entry: raw.to_string(),
            reason: "absolute path inside archive".to_string(),
        });
    }
    if raw.contains('\\') {
        return Err(EngineError::UnsafeArchiveEntry {
            archive: archive.to_path_buf(),
            entry: raw.to_string(),
            reason: "backslash path separator inside archive".to_string(),
        });
    }
    // Reject Windows drive-letter prefixes and NTFS Alternate Data Streams (`:`).
    if raw.contains(':') {
        return Err(EngineError::UnsafeArchiveEntry {
            archive: archive.to_path_buf(),
            entry: raw.to_string(),
            reason: "colon (Windows drive prefix or NTFS ADS) inside archive".to_string(),
        });
    }

    let mut clean = PathBuf::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(EngineError::UnsafeArchiveEntry {
                archive: archive.to_path_buf(),
                entry: raw.to_string(),
                reason: "parent directory traversal (`..`)".to_string(),
            });
        }
        if is_windows_reserved_name(seg) {
            return Err(EngineError::UnsafeArchiveEntry {
                archive: archive.to_path_buf(),
                entry: raw.to_string(),
                reason: format!("Windows reserved device name '{seg}' inside archive"),
            });
        }
        clean.push(seg);
    }

    // Double-check via std::path::Path components.
    for comp in clean.components() {
        match comp {
            Component::Normal(_) => {}
            _ => {
                return Err(EngineError::UnsafeArchiveEntry {
                    archive: archive.to_path_buf(),
                    entry: raw.to_string(),
                    reason: "non-normal path component".to_string(),
                });
            }
        }
    }

    Ok(clean)
}

fn is_windows_reserved_name(seg: &str) -> bool {
    let stem = seg
        .split('.')
        .next()
        .unwrap_or(seg)
        .trim_end_matches([' ', '.'])
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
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

/// Inspect raw ZIP bytes by locating the End of Central Directory (EOCD) and walking
/// Central Directory entries directly (eliminating `comp_size = 0xFFFF_FFFF` jump-skip
/// and rejecting Unix/macOS symlinks, FIFOs, devices, sockets, and local/CD mismatches).
pub fn inspect_zip_bytes(data: &[u8], archive_label: &Path) -> Result<Vec<PathBuf>, EngineError> {
    let eocd_pos = find_zip_eocd(data).ok_or_else(|| EngineError::UnsafeArchiveEntry {
        archive: archive_label.to_path_buf(),
        entry: "<missing-eocd>".to_string(),
        reason: "missing or invalid ZIP End of Central Directory record".to_string(),
    })?;

    let cd_entries = u16::from_le_bytes([data[eocd_pos + 10], data[eocd_pos + 11]]);
    let cd_size = u32::from_le_bytes([
        data[eocd_pos + 12],
        data[eocd_pos + 13],
        data[eocd_pos + 14],
        data[eocd_pos + 15],
    ]);
    let cd_offset = u32::from_le_bytes([
        data[eocd_pos + 16],
        data[eocd_pos + 17],
        data[eocd_pos + 18],
        data[eocd_pos + 19],
    ]);
    if cd_entries == u16::MAX || cd_size == u32::MAX || cd_offset == u32::MAX {
        return Err(EngineError::UnsafeArchiveEntry {
            archive: archive_label.to_path_buf(),
            entry: "<zip64>".to_string(),
            reason: "ZIP64 archive requires external listing verification".to_string(),
        });
    }

    let cd_start = cd_offset as usize;
    let cd_end =
        cd_start
            .checked_add(cd_size as usize)
            .ok_or_else(|| EngineError::UnsafeArchiveEntry {
                archive: archive_label.to_path_buf(),
                entry: "<cd-overflow>".to_string(),
                reason: "central directory offset/size overflow".to_string(),
            })?;
    if cd_end > eocd_pos {
        return Err(EngineError::UnsafeArchiveEntry {
            archive: archive_label.to_path_buf(),
            entry: "<cd-bounds>".to_string(),
            reason: "central directory extends beyond EOCD".to_string(),
        });
    }

    let mut entries = Vec::with_capacity(usize::from(cd_entries));
    let mut offset = cd_start;
    for _ in 0..cd_entries {
        if offset + 46 > cd_end || data[offset..offset + 4] != [0x50, 0x4B, 0x01, 0x02] {
            return Err(EngineError::UnsafeArchiveEntry {
                archive: archive_label.to_path_buf(),
                entry: "<truncated-cd-header>".to_string(),
                reason: "invalid or truncated ZIP central directory header".to_string(),
            });
        }
        let version_made_by = u16::from_le_bytes([data[offset + 4], data[offset + 5]]);
        let name_len = u16::from_le_bytes([data[offset + 28], data[offset + 29]]) as usize;
        let extra_len = u16::from_le_bytes([data[offset + 30], data[offset + 31]]) as usize;
        let comment_len = u16::from_le_bytes([data[offset + 32], data[offset + 33]]) as usize;
        let ext_attr = u32::from_le_bytes([
            data[offset + 38],
            data[offset + 39],
            data[offset + 40],
            data[offset + 41],
        ]);
        let local_offset = u32::from_le_bytes([
            data[offset + 42],
            data[offset + 43],
            data[offset + 44],
            data[offset + 45],
        ]);

        let name_start = offset + 46;
        let name_end =
            name_start
                .checked_add(name_len)
                .ok_or_else(|| EngineError::UnsafeArchiveEntry {
                    archive: archive_label.to_path_buf(),
                    entry: "<cd-name-overflow>".to_string(),
                    reason: "ZIP central directory filename overflow".to_string(),
                })?;
        let next = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .ok_or_else(|| EngineError::UnsafeArchiveEntry {
                archive: archive_label.to_path_buf(),
                entry: "<cd-next-overflow>".to_string(),
                reason: "ZIP central directory entry size overflow".to_string(),
            })?;
        if next > cd_end {
            return Err(EngineError::UnsafeArchiveEntry {
                archive: archive_label.to_path_buf(),
                entry: "<truncated-cd-entry>".to_string(),
                reason: "ZIP central directory entry exceeds directory bounds".to_string(),
            });
        }

        let name_bytes = &data[name_start..name_end];
        let name = String::from_utf8_lossy(name_bytes);
        // Reject symlinks, FIFOs, devices, and sockets for Unix (3) and macOS/Darwin (19).
        let creator_os = version_made_by >> 8;
        if matches!(creator_os, 3 | 19) {
            let file_type = (ext_attr >> 16) & 0o170000;
            if matches!(
                file_type,
                0o120000 | 0o010000 | 0o020000 | 0o060000 | 0o140000
            ) {
                return Err(EngineError::UnsafeArchiveEntry {
                    archive: archive_label.to_path_buf(),
                    entry: name.into_owned(),
                    reason: "symlink, FIFO, device, or socket entry inside ZIP archive".to_string(),
                });
            }
        }
        let clean = validate_archive_entry_path(&name, archive_label)?;

        // Cross-check the corresponding Local File Header to prevent CD/local mismatch smuggling.
        if local_offset != u32::MAX {
            let lfh = local_offset as usize;
            if lfh + 30 > cd_start || data[lfh..lfh + 4] != [0x50, 0x4B, 0x03, 0x04] {
                return Err(EngineError::UnsafeArchiveEntry {
                    archive: archive_label.to_path_buf(),
                    entry: name.into_owned(),
                    reason: "invalid or out-of-bounds ZIP local file header".to_string(),
                });
            }
            let lfh_name_len = u16::from_le_bytes([data[lfh + 26], data[lfh + 27]]) as usize;
            let lfh_name_start = lfh + 30;
            let lfh_name_end = lfh_name_start.checked_add(lfh_name_len).ok_or_else(|| {
                EngineError::UnsafeArchiveEntry {
                    archive: archive_label.to_path_buf(),
                    entry: name.to_string(),
                    reason: "ZIP local file header name overflow".to_string(),
                }
            })?;
            if lfh_name_end > cd_start {
                return Err(EngineError::UnsafeArchiveEntry {
                    archive: archive_label.to_path_buf(),
                    entry: name.into_owned(),
                    reason: "truncated ZIP local file header name".to_string(),
                });
            }
            let lfh_name_bytes = &data[lfh_name_start..lfh_name_end];
            if lfh_name_bytes != name_bytes {
                return Err(EngineError::UnsafeArchiveEntry {
                    archive: archive_label.to_path_buf(),
                    entry: name.into_owned(),
                    reason: "ZIP local header filename does not match central directory"
                        .to_string(),
                });
            }
        }

        if !clean.as_os_str().is_empty() && !entries.contains(&clean) {
            entries.push(clean);
        }
        offset = next;
    }

    if offset != cd_end {
        return Err(EngineError::UnsafeArchiveEntry {
            archive: archive_label.to_path_buf(),
            entry: "<cd-trailing>".to_string(),
            reason: "unexpected trailing bytes in ZIP central directory".to_string(),
        });
    }
    Ok(entries)
}

fn find_zip_eocd(data: &[u8]) -> Option<usize> {
    if data.len() < 22 {
        return None;
    }
    let min_pos = data.len().saturating_sub(22 + usize::from(u16::MAX));
    for pos in (min_pos..=data.len() - 22).rev() {
        if data[pos..pos + 4] == [0x50, 0x4B, 0x05, 0x06] {
            let comment_len = u16::from_le_bytes([data[pos + 20], data[pos + 21]]) as usize;
            if pos + 22 + comment_len == data.len() {
                return Some(pos);
            }
        }
    }
    None
}

/// Inspect an uncompressed POSIX/ustar TAR byte slice for path traversal and unsafe entries.
pub fn inspect_tar_bytes(data: &[u8], archive_label: &Path) -> Result<Vec<PathBuf>, EngineError> {
    let mut entries = Vec::new();
    let mut offset = 0_usize;
    while offset + 512 <= data.len() {
        let block = &data[offset..offset + 512];
        if block.iter().all(|b| *b == 0) {
            break;
        }
        let name_raw = read_cstr(&block[0..100]);
        let prefix_raw = if &block[257..262] == b"ustar" {
            read_cstr(&block[345..500])
        } else {
            String::new()
        };
        let full_name = if prefix_raw.is_empty() {
            name_raw
        } else {
            format!("{prefix_raw}/{name_raw}")
        };
        let typeflag = block[156];
        if matches!(
            typeflag,
            b'1' | b'2' | b'3' | b'4' | b'6' | b'L' | b'K' | b'x' | b'g'
        ) {
            return Err(EngineError::UnsafeArchiveEntry {
                archive: archive_label.to_path_buf(),
                entry: full_name,
                reason: "unsafe TAR entry type (link, device, FIFO, GNU long name/link, or PAX extended header)".to_string(),
            });
        }
        let clean = validate_archive_entry_path(&full_name, archive_label)?;
        if !clean.as_os_str().is_empty() {
            entries.push(clean);
        }
        let size_octal = read_cstr(&block[124..136]);
        let size = usize::from_str_radix(size_octal.trim(), 8).map_err(|_| {
            EngineError::UnsafeArchiveEntry {
                archive: archive_label.to_path_buf(),
                entry: full_name.clone(),
                reason: "invalid octal size in TAR header".to_string(),
            }
        })?;
        let data_blocks =
            size.div_ceil(512)
                .checked_mul(512)
                .ok_or_else(|| EngineError::UnsafeArchiveEntry {
                    archive: archive_label.to_path_buf(),
                    entry: full_name.clone(),
                    reason: "TAR entry size overflow".to_string(),
                })?;
        let next_offset = offset
            .checked_add(512)
            .and_then(|o| o.checked_add(data_blocks))
            .ok_or_else(|| EngineError::UnsafeArchiveEntry {
                archive: archive_label.to_path_buf(),
                entry: full_name.clone(),
                reason: "TAR entry offset overflow".to_string(),
            })?;
        if next_offset > data.len() {
            return Err(EngineError::UnsafeArchiveEntry {
                archive: archive_label.to_path_buf(),
                entry: full_name,
                reason: "TAR entry extends beyond archive size".to_string(),
            });
        }
        offset = next_offset;
    }
    Ok(entries)
}

fn read_cstr(slice: &[u8]) -> String {
    let end = slice.iter().position(|b| *b == 0).unwrap_or(slice.len());
    String::from_utf8_lossy(&slice[..end]).into_owned()
}

/// Inspect an archive on disk prior to extraction, rejecting zip-slip and symlink entries.
pub fn validate_archive_before_unpack(
    archive: &Path,
    format: ArchiveFormat,
) -> Result<(), EngineError> {
    match format {
        ArchiveFormat::Zip => {
            let meta = std::fs::metadata(archive).map_err(|source| EngineError::Io {
                op: "stat zip archive",
                source,
            })?;
            if meta.len() <= MAX_ZIP_INSPECT_BYTES as u64 {
                let bytes = std::fs::read(archive).map_err(|source| EngineError::Io {
                    op: "read zip archive",
                    source,
                })?;
                inspect_zip_bytes(&bytes, archive)?;
            } else {
                inspect_via_listing_cmd(archive, format)?;
            }
        }
        ArchiveFormat::Tar => {
            let meta = std::fs::metadata(archive).map_err(|source| EngineError::Io {
                op: "stat tar archive",
                source,
            })?;
            if meta.len() <= MAX_ZIP_INSPECT_BYTES as u64 {
                let bytes = std::fs::read(archive).map_err(|source| EngineError::Io {
                    op: "read tar archive",
                    source,
                })?;
                inspect_tar_bytes(&bytes, archive)?;
            } else {
                inspect_via_listing_cmd(archive, format)?;
            }
        }
        ArchiveFormat::TarGz => {
            inspect_via_listing_cmd(archive, format)?;
        }
    }
    Ok(())
}

fn inspect_via_listing_cmd(archive: &Path, format: ArchiveFormat) -> Result<(), EngineError> {
    let arch_s = archive.to_string_lossy();
    let use_unzip =
        matches!(format, ArchiveFormat::Zip) && !cfg!(any(windows, target_os = "macos"));

    if use_unzip {
        let names_out = run_cmd_bounded_timeout(
            Path::new("unzip"),
            &["-Z", "-1", arch_s.as_ref()],
            LISTING_TIMEOUT,
            MAX_LISTING_OUTPUT_BYTES,
        )
        .map_err(|source| EngineError::Io {
            op: "inspect zip entry names",
            source,
        })?;
        if !names_out.status.success() {
            return Err(EngineError::UnsafeArchiveEntry {
                archive: archive.to_path_buf(),
                entry: "<listing>".to_string(),
                reason: String::from_utf8_lossy(&names_out.stderr)
                    .trim()
                    .to_string(),
            });
        }
        let long_out = run_cmd_bounded_timeout(
            Path::new("unzip"),
            &["-Z", "-l", arch_s.as_ref()],
            LISTING_TIMEOUT,
            MAX_LISTING_OUTPUT_BYTES,
        )
        .map_err(|source| EngineError::Io {
            op: "inspect zip entry permissions",
            source,
        })?;
        if !long_out.status.success() {
            return Err(EngineError::UnsafeArchiveEntry {
                archive: archive.to_path_buf(),
                entry: "<listing>".to_string(),
                reason: String::from_utf8_lossy(&long_out.stderr).trim().to_string(),
            });
        }

        let long_text = String::from_utf8_lossy(&long_out.stdout);
        let mut long_count = 0_usize;
        for line in long_text.lines() {
            if line.chars().any(char::is_control) {
                return Err(EngineError::UnsafeArchiveEntry {
                    archive: archive.to_path_buf(),
                    entry: line.to_string(),
                    reason: "control character in archive listing".to_string(),
                });
            }
            let trimmed = line.trim();
            if trimmed.is_empty()
                || trimmed.starts_with("Archive:")
                || trimmed.starts_with("Length")
                || trimmed.starts_with("----")
                || is_unzip_summary_line(trimmed)
            {
                continue;
            }
            let first = trimmed.chars().next().unwrap_or('\0');
            if matches!(first, 'l' | 'h' | 'c' | 'b' | 'p' | 's') || !matches!(first, '-' | 'd') {
                return Err(EngineError::UnsafeArchiveEntry {
                    archive: archive.to_path_buf(),
                    entry: trimmed.to_string(),
                    reason: "unsafe or unrecognized entry type in ZIP archive".to_string(),
                });
            }
            long_count += 1;
        }

        let names_text = String::from_utf8_lossy(&names_out.stdout);
        let mut name_count = 0_usize;
        for raw in names_text.lines() {
            if raw.is_empty() {
                continue;
            }
            if raw.starts_with('-') {
                return Err(EngineError::UnsafeArchiveEntry {
                    archive: archive.to_path_buf(),
                    entry: raw.to_string(),
                    reason: "leading dash entry path in archive".to_string(),
                });
            }
            validate_archive_entry_path(raw, archive)?;
            name_count += 1;
        }
        if name_count != long_count {
            return Err(EngineError::UnsafeArchiveEntry {
                archive: archive.to_path_buf(),
                entry: "<listing-mismatch>".to_string(),
                reason: format!(
                    "ZIP listing count mismatch (names={name_count}, entries={long_count}; possible embedded newline)"
                ),
            });
        }
        return Ok(());
    }

    let tar_args: [&str; 2] = match format {
        ArchiveFormat::TarGz => ["-tvzf", arch_s.as_ref()],
        ArchiveFormat::Tar | ArchiveFormat::Zip => ["-tvf", arch_s.as_ref()],
    };
    let out = run_cmd_bounded_timeout(
        Path::new("tar"),
        &tar_args,
        LISTING_TIMEOUT,
        MAX_LISTING_OUTPUT_BYTES,
    )
    .map_err(|source| EngineError::Io {
        op: "inspect archive listing",
        source,
    })?;
    if !out.status.success() {
        return Err(EngineError::UnsafeArchiveEntry {
            archive: archive.to_path_buf(),
            entry: "<listing>".to_string(),
            reason: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        if line.chars().any(char::is_control) {
            return Err(EngineError::UnsafeArchiveEntry {
                archive: archive.to_path_buf(),
                entry: line.to_string(),
                reason: "control character in tar listing".to_string(),
            });
        }
        let first = line.chars().next().unwrap_or('\0');
        if matches!(first, 'l' | 'h' | 'c' | 'b' | 'p' | 's') || !matches!(first, '-' | 'd') {
            return Err(EngineError::UnsafeArchiveEntry {
                archive: archive.to_path_buf(),
                entry: line.to_string(),
                reason: "symlink, hardlink, device, FIFO, or unrecognized entry type in archive"
                    .to_string(),
            });
        }
        if line.contains(" -> ") || line.contains(" link to ") {
            return Err(EngineError::UnsafeArchiveEntry {
                archive: archive.to_path_buf(),
                entry: line.to_string(),
                reason: "symlink/hardlink target inside archive".to_string(),
            });
        }
        let entry_path =
            extract_tar_listing_path(line).ok_or_else(|| EngineError::UnsafeArchiveEntry {
                archive: archive.to_path_buf(),
                entry: line.to_string(),
                reason: "could not parse path from tar listing line".to_string(),
            })?;
        if entry_path.starts_with('-') {
            return Err(EngineError::UnsafeArchiveEntry {
                archive: archive.to_path_buf(),
                entry: entry_path.to_string(),
                reason: "leading dash entry path in archive".to_string(),
            });
        }
        validate_archive_entry_path(entry_path, archive)?;
    }
    Ok(())
}

/// Extract the full entry filename (preserving internal spaces) from a `tar -tvf` line.
/// Supports GNU tar (`YYYY-MM-DD HH:MM <path>`) and bsdtar (8 whitespace columns before `<path>`).
fn extract_tar_listing_path(line: &str) -> Option<&str> {
    // GNU tar format: `-rw-r--r-- user/group 123 2026-01-02 03:04 path with spaces`
    let mut cols = 0_usize;
    let bytes = line.as_bytes();
    let mut i = 0_usize;
    let mut prev_start = 0_usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        while i < bytes.len() && bytes[i] != b' ' {
            i += 1;
        }
        let tok = &line[start..i];
        cols += 1;
        if cols == 5 {
            let prev = &line[prev_start..];
            let is_gnu_date = prev.len() >= 10
                && prev.as_bytes()[4] == b'-'
                && prev.as_bytes()[7] == b'-'
                && prev.as_bytes()[..4].iter().all(|b| b.is_ascii_digit());
            if is_gnu_date && tok.contains(':') && i < bytes.len() && bytes[i] == b' ' {
                return Some(&line[i + 1..]);
            }
        }
        if cols == 8 && i < bytes.len() && bytes[i] == b' ' {
            return Some(&line[i + 1..]);
        }
        prev_start = start;
    }
    None
}

/// Unpack a verified archive into `dest_dir` safely (with zip-slip protection).
pub fn unpack_archive(
    archive: &Path,
    format: ArchiveFormat,
    dest_dir: &Path,
) -> Result<(), EngineError> {
    validate_archive_before_unpack(archive, format)?;

    let parent = dest_dir.parent().unwrap_or(dest_dir);
    std::fs::create_dir_all(parent).map_err(|source| EngineError::Io {
        op: "create staging parent",
        source,
    })?;
    let seq = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let base_name = dest_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("engine");
    let staging = parent.join(format!(
        ".staging-{base_name}-{}-{nanos}-{seq}",
        std::process::id()
    ));
    std::fs::create_dir(&staging).map_err(|source| EngineError::Io {
        op: "create staging dir",
        source,
    })?;

    let status = match format {
        ArchiveFormat::TarGz => Command::new("tar")
            .arg("-xzf")
            .arg(archive)
            .arg("-C")
            .arg(&staging)
            .status(),
        ArchiveFormat::Tar => Command::new("tar")
            .arg("-xf")
            .arg(archive)
            .arg("-C")
            .arg(&staging)
            .status(),
        ArchiveFormat::Zip => {
            if cfg!(any(windows, target_os = "macos")) {
                Command::new("tar")
                    .arg("-xf")
                    .arg(archive)
                    .arg("-C")
                    .arg(&staging)
                    .status()
            } else {
                Command::new("unzip")
                    .arg("-o")
                    .arg("-qq")
                    .arg(archive)
                    .arg("-d")
                    .arg(&staging)
                    .status()
            }
        }
    }
    .map_err(|source| {
        let _ = std::fs::remove_dir_all(&staging);
        EngineError::Io {
            op: "run archive extractor",
            source,
        }
    })?;

    if !status.success() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(EngineError::UnsafeArchiveEntry {
            archive: archive.to_path_buf(),
            entry: "<extract>".to_string(),
            reason: format!("extractor exited with status {status}"),
        });
    }

    // Move existing install aside first so a failed rename can roll back cleanly.
    let backup = parent.join(format!(
        ".backup-{base_name}-{}-{nanos}-{seq}",
        std::process::id()
    ));
    let had_existing = dest_dir.exists();
    if had_existing {
        if let Err(source) = std::fs::rename(dest_dir, &backup) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(EngineError::Io {
                op: "backup existing install dir",
                source,
            });
        }
    }
    if let Err(source) = std::fs::rename(&staging, dest_dir) {
        if had_existing {
            let _ = std::fs::rename(&backup, dest_dir);
        }
        let _ = std::fs::remove_dir_all(&staging);
        return Err(EngineError::Io {
            op: "move unpacked engine into place",
            source,
        });
    }
    if had_existing {
        let _ = std::fs::remove_dir_all(&backup);
    }
    Ok(())
}

fn is_unzip_summary_line(line: &str) -> bool {
    let mut parts = line.split_whitespace();
    let Some(first) = parts.next() else {
        return false;
    };
    let Some(second) = parts.next() else {
        return false;
    };
    let Some(third) = parts.next() else {
        return false;
    };
    first.bytes().all(|b| b.is_ascii_digit())
        && second.bytes().all(|b| b.is_ascii_digit())
        && (third == "file" || third == "files")
        && parts.next().is_none()
}

/// Compute lowercase hex SHA-256 of `path` using bounded streaming reads.
pub fn compute_file_sha256(path: &Path) -> Result<String, EngineError> {
    let mut file = std::fs::File::open(path).map_err(|source| EngineError::Io {
        op: "open file for sha256",
        source,
    })?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; IO_CHUNK_BYTES];
    loop {
        let n = file.read(&mut buf).map_err(|source| EngineError::Io {
            op: "read file for sha256",
            source,
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

fn validate_sha256_hex(expected_hex: &str, backend_label: &str) -> Result<String, EngineError> {
    let expected = expected_hex.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(EngineError::ChecksumMismatch {
            backend: backend_label.to_string(),
            expected: expected_hex.to_string(),
            actual: "invalid or unpinned sha256 in manifest".to_string(),
        });
    }
    Ok(expected)
}

/// Verify SHA-256 checksum of `path` against `expected_hex`.
pub fn verify_file_sha256(
    path: &Path,
    expected_hex: &str,
    backend_label: &str,
) -> Result<(), EngineError> {
    let expected = validate_sha256_hex(expected_hex, backend_label)?;
    let actual = compute_file_sha256(path)?;
    if actual != expected {
        return Err(EngineError::ChecksumMismatch {
            backend: backend_label.to_string(),
            expected,
            actual,
        });
    }
    Ok(())
}

/// Check available disk space at `path` (canonicalizing the closest existing ancestor).
pub fn check_disk_space(path: &Path, required_bytes: u64) -> Result<(), EngineError> {
    if required_bytes == 0 {
        warn!(
            path = %path.display(),
            "skipping disk space check because expected download size is unknown (0 bytes)"
        );
        return Ok(());
    }
    let mut probe = path;
    while !probe.exists() {
        match probe.parent() {
            Some(p) if !p.as_os_str().is_empty() => probe = p,
            _ => break,
        }
    }
    let canon_probe = std::fs::canonicalize(probe).unwrap_or_else(|_| probe.to_path_buf());
    let disks = Disks::new_with_refreshed_list();
    let mut best_mount_len = 0_usize;
    let mut best_avail: Option<u64> = None;
    for disk in &disks {
        let mount = std::fs::canonicalize(disk.mount_point())
            .unwrap_or_else(|_| disk.mount_point().to_path_buf());
        if canon_probe.starts_with(&mount) {
            let len = mount.as_os_str().len();
            if len >= best_mount_len {
                best_mount_len = len;
                best_avail = Some(disk.available_space());
            }
        }
    }
    if let Some(avail) = best_avail {
        if avail < required_bytes {
            return Err(EngineError::InsufficientDisk {
                path: path.to_path_buf(),
                needed_bytes: required_bytes,
                available_bytes: avail,
            });
        }
    } else {
        warn!(
            path = %canon_probe.display(),
            "could not determine mount point for disk space check"
        );
    }
    Ok(())
}

fn build_safe_download_client(orig_is_loopback: bool) -> Result<reqwest::Client, EngineError> {
    let policy = Policy::custom(move |attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        let next = attempt.url();
        let Some(host) = next.host_str() else {
            return attempt.error("redirect URL missing host");
        };
        match next.scheme() {
            "https" => {
                if !orig_is_loopback && is_disallowed_redirect_host(host) {
                    return attempt.error("blocked redirect to private or loopback host");
                }
                attempt.follow()
            }
            "http" if orig_is_loopback && is_loopback_host(host) => attempt.follow(),
            "http" => attempt.error("blocked HTTPS-to-HTTP or non-loopback HTTP redirect"),
            _ => attempt.error("blocked redirect to unsupported URL scheme"),
        }
    });
    let mut builder = reqwest::Client::builder()
        .redirect(policy)
        .connect_timeout(Duration::from_secs(30));
    if orig_is_loopback {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|err| EngineError::Download {
        url: "<client>".to_string(),
        reason: format!("failed to build download HTTP client: {err}"),
    })
}

fn parse_content_range(header: &str) -> Option<(u64, u64, Option<u64>)> {
    let rest = header.trim().strip_prefix("bytes ")?;
    let (range_part, total_part) = rest.split_once('/')?;
    let (start_s, end_s) = range_part.split_once('-')?;
    let start: u64 = start_s.trim().parse().ok()?;
    let end: u64 = end_s.trim().parse().ok()?;
    if end < start {
        return None;
    }
    let total = if total_part.trim() == "*" {
        None
    } else {
        Some(total_part.trim().parse::<u64>().ok()?)
    };
    Some((start, end, total))
}

/// Download `url` to `dest_path` using a `.part` file, ETag/`If-Range` tracking,
/// HTTPS + safe redirect enforcement, streaming byte cap, and HTTP `Range` resume.
pub async fn download_with_resume(
    _client: &reqwest::Client,
    url: &str,
    dest_path: &Path,
    expected_bytes: u64,
) -> Result<(), EngineError> {
    let orig_is_loopback = validate_download_url(url).map_err(|reason| EngineError::Download {
        url: url.to_string(),
        reason,
    })?;
    let safe_client = build_safe_download_client(orig_is_loopback)?;

    if let Some(parent) = dest_path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| EngineError::Io {
            op: "create download directory",
            source,
        })?;
    }
    // Require space for both archive download and unpacked binaries.
    check_disk_space(dest_path, expected_bytes.saturating_mul(2))?;

    let part_path = dest_path.with_extension("part");
    let etag_path = dest_path.with_extension("etag");
    let existing_len = std::fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
    let max_bytes = if expected_bytes > 0 {
        expected_bytes
    } else {
        MAX_UNKNOWN_DOWNLOAD_BYTES
    };

    let mut req = safe_client.get(url);
    if existing_len > 0 {
        req = req.header(RANGE, format!("bytes={existing_len}-"));
        if let Ok(etag) = std::fs::read_to_string(&etag_path) {
            let trimmed = etag.trim();
            if !trimmed.is_empty() && !trimmed.contains(['\r', '\n']) {
                req = req.header(IF_RANGE, trimmed);
            }
        }
    }

    let resp = req.send().await.map_err(|err| EngineError::Download {
        url: url.to_string(),
        reason: err.to_string(),
    })?;

    let status = resp.status();
    if status.as_u16() == 416 && expected_bytes > 0 && existing_len == expected_bytes {
        let _ = std::fs::remove_file(&etag_path);
        std::fs::rename(&part_path, dest_path).map_err(|source| EngineError::Io {
            op: "finalize already-completed download",
            source,
        })?;
        return Ok(());
    }
    if !status.is_success() {
        return Err(EngineError::Download {
            url: url.to_string(),
            reason: format!("HTTP {status}"),
        });
    }

    let resp_etag = resp
        .headers()
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains(['\r', '\n']))
        .map(str::to_string);

    let append = if status.as_u16() == 206 {
        let cr_str = resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| EngineError::Download {
                url: url.to_string(),
                reason: "HTTP 206 response missing Content-Range header".to_string(),
            })?;
        let (start, end, total) =
            parse_content_range(cr_str).ok_or_else(|| EngineError::Download {
                url: url.to_string(),
                reason: format!("invalid Content-Range header '{cr_str}'"),
            })?;
        if start != existing_len {
            return Err(EngineError::Download {
                url: url.to_string(),
                reason: format!(
                    "mismatched HTTP 206 Content-Range start (expected {existing_len}, got {start})"
                ),
            });
        }
        if let Some(total_len) = total {
            if expected_bytes > 0 && total_len != expected_bytes {
                return Err(EngineError::Download {
                    url: url.to_string(),
                    reason: format!(
                        "mismatched HTTP 206 total length (expected {expected_bytes}, got {total_len})"
                    ),
                });
            }
            if total_len > max_bytes {
                return Err(EngineError::Download {
                    url: url.to_string(),
                    reason: format!("remote asset size {total_len} exceeds limit {max_bytes}"),
                });
            }
        }
        if end.saturating_add(1) > max_bytes {
            return Err(EngineError::Download {
                url: url.to_string(),
                reason: format!("Content-Range end {end} exceeds limit {max_bytes}"),
            });
        }
        true
    } else {
        false
    };

    if let Some(etag) = resp_etag {
        let _ = std::fs::write(&etag_path, etag.as_bytes());
    } else if !append {
        let _ = std::fs::remove_file(&etag_path);
    }

    let mut out_file = if append {
        tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&part_path)
            .await
            .map_err(|source| EngineError::Io {
                op: "open .part download for append",
                source,
            })?
    } else {
        tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&part_path)
            .await
            .map_err(|source| EngineError::Io {
                op: "create .part download file",
                source,
            })?
    };

    let mut written_bytes = if append { existing_len } else { 0 };
    let mut stream = resp.bytes_stream();
    loop {
        let chunk_res = match tokio::time::timeout(DOWNLOAD_CHUNK_TIMEOUT, stream.next()).await {
            Ok(Some(res)) => res,
            Ok(None) => break,
            Err(_) => {
                return Err(EngineError::Download {
                    url: url.to_string(),
                    reason: format!(
                        "download stalled for {}s without receiving data",
                        DOWNLOAD_CHUNK_TIMEOUT.as_secs()
                    ),
                });
            }
        };
        let bytes = chunk_res.map_err(|err| EngineError::Download {
            url: url.to_string(),
            reason: err.to_string(),
        })?;
        written_bytes = written_bytes.saturating_add(bytes.len() as u64);
        if written_bytes > max_bytes {
            drop(out_file);
            let _ = std::fs::remove_file(&part_path);
            let _ = std::fs::remove_file(&etag_path);
            return Err(EngineError::Download {
                url: url.to_string(),
                reason: format!("download exceeded maximum allowed size ({max_bytes} bytes)"),
            });
        }
        out_file
            .write_all(&bytes)
            .await
            .map_err(|source| EngineError::Io {
                op: "write downloaded chunk",
                source,
            })?;
    }
    out_file.flush().await.map_err(|source| EngineError::Io {
        op: "flush downloaded archive",
        source,
    })?;
    out_file
        .sync_all()
        .await
        .map_err(|source| EngineError::Io {
            op: "sync downloaded archive",
            source,
        })?;
    drop(out_file);

    let _ = std::fs::remove_file(&etag_path);
    std::fs::rename(&part_path, dest_path).map_err(|source| EngineError::Io {
        op: "finalize downloaded archive",
        source,
    })?;
    Ok(())
}

/// Download, checksum-verify, unpack, mark executable, and register an [`EngineAsset`].
pub async fn install_asset(
    mgr: &EngineManager,
    client: &reqwest::Client,
    asset: &EngineAsset,
) -> Result<InstalledEngine, EngineError> {
    if asset.sha256.trim() == "pending-release-pin" {
        return Err(EngineError::ChecksumMismatch {
            backend: asset.backend.to_string(),
            expected: "pinned 64-hex sha256".to_string(),
            actual:
                "pending-release-pin (set KODAI_ENGINE_MANIFEST or install system llama-server)"
                    .to_string(),
        });
    }
    let expected_sha = validate_sha256_hex(&asset.sha256, asset.backend.as_str())?;

    let install_dir = mgr.engine_install_dir(&asset.engine_version, asset.backend);
    let downloads_dir = mgr.engines_dir().join("downloads");
    let ext = match asset.archive_format {
        ArchiveFormat::TarGz => "tar.gz",
        ArchiveFormat::Tar => "tar",
        ArchiveFormat::Zip => "zip",
    };
    let archive_path = downloads_dir.join(format!(
        "{}-{}.{ext}",
        asset.engine_version,
        asset.backend.as_str()
    ));

    download_with_resume(client, &asset.url, &archive_path, asset.size_bytes).await?;
    let install_result = (|| -> Result<InstalledEngine, EngineError> {
        verify_file_sha256(&archive_path, &expected_sha, asset.backend.as_str())?;
        unpack_archive(&archive_path, asset.archive_format, &install_dir)?;

        let server_binary = find_binary_in_dir(&install_dir, &asset.binaries).ok_or_else(|| {
            EngineError::ManifestInvalid {
                reason: format!(
                    "expected binary {:?} not found inside unpacked '{}'",
                    asset.binaries,
                    install_dir.display()
                ),
            }
        })?;

        mark_executable_and_clear_quarantine(&server_binary)?;
        for bin_name in &asset.binaries {
            if let Some(bin) = find_binary_in_dir(&install_dir, std::slice::from_ref(bin_name)) {
                mark_executable_and_clear_quarantine(&bin)?;
            }
        }
        clear_quarantine_dylibs(&install_dir, 0);

        let entry = InstalledEngine {
            version: asset.engine_version.clone(),
            backend: asset.backend,
            install_dir: install_dir.clone(),
            server_binary,
            sha256: expected_sha.clone(),
        };
        mgr.register_installed(entry.clone())?;
        Ok(entry)
    })();

    // Always remove downloaded archive after install or checksum/unpack failure.
    let _ = std::fs::remove_file(&archive_path);
    install_result
}

fn mark_executable_and_clear_quarantine(path: &Path) -> Result<(), EngineError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(path).map_err(|source| EngineError::Io {
            op: "stat installed binary",
            source,
        })?;
        let mut perms = meta.permissions();
        // Mask strictly to 0o755 to drop group/other write and setuid/setgid bits.
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).map_err(|source| EngineError::Io {
            op: "chmod 0755 installed binary",
            source,
        })?;
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("xattr")
            .args(["-d", "com.apple.quarantine"])
            .arg(path)
            .output();
    }
    #[cfg(not(any(unix, target_os = "macos")))]
    {
        let _ = path;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn clear_quarantine_dylibs(root: &Path, depth: usize) {
    if depth > 8 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let p = entry.path();
        if ft.is_dir() {
            clear_quarantine_dylibs(&p, depth + 1);
        } else if ft.is_file() && p.extension().and_then(|s| s.to_str()) == Some("dylib") {
            let _ = Command::new("xattr")
                .args(["-d", "com.apple.quarantine"])
                .arg(&p)
                .output();
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn clear_quarantine_dylibs(_root: &Path, _depth: usize) {}

/// Encode bytes as lowercase hex.
pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Write a tiny uncompressed TAR archive from `(relative_path, content)` pairs (used in tests).
pub fn build_test_tar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, content) in entries {
        let mut hdr = [0_u8; 512];
        let name_bytes = name.as_bytes();
        let copy_len = name_bytes.len().min(100);
        hdr[..copy_len].copy_from_slice(&name_bytes[..copy_len]);
        hdr[100..108].copy_from_slice(b"0000755\0");
        hdr[108..116].copy_from_slice(b"0000000\0");
        hdr[116..124].copy_from_slice(b"0000000\0");
        let size_str = format!("{:011o}\0", content.len());
        hdr[124..136].copy_from_slice(size_str.as_bytes());
        hdr[136..148].copy_from_slice(b"00000000000\0");
        hdr[148..156].fill(b' ');
        hdr[156] = b'0';
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        let cksum: u32 = hdr.iter().map(|b| u32::from(*b)).sum();
        let cksum_str = format!("{cksum:06o}\0 ");
        hdr[148..156].copy_from_slice(cksum_str.as_bytes());
        out.extend_from_slice(&hdr);
        out.extend_from_slice(content);
        let pad = (512 - (content.len() % 512)) % 512;
        out.resize(out.len() + pad, 0);
    }
    out.resize(out.len() + 1024, 0);
    out
}

/// Touch helper for test fixtures.
pub fn write_bytes_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)?;
    f.write_all(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::BackendKind;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn rejects_zip_slip_and_unsafe_paths() {
        let archive = Path::new("evil.zip");
        for bad in [
            "../evil",
            "sub/../../evil",
            "/etc/passwd",
            "\\Windows\\System32\\cmd.exe",
            "C:evil.exe",
            "file.exe:stream",
            "dir\\file",
            "bad\0name",
            "bad\nname",
            "CON",
            "sub/nul.txt",
            "COM1.",
            "LPT9.exe",
        ] {
            assert!(
                validate_archive_entry_path(bad, archive).is_err(),
                "expected rejection for '{bad}'"
            );
        }
        assert_eq!(
            validate_archive_entry_path("bin/llama-server", archive).expect("valid"),
            PathBuf::from("bin/llama-server")
        );
    }

    fn build_minimal_zip(name: &[u8], lfh_name: &[u8], creator_os: u16, ext_attr: u32) -> Vec<u8> {
        let mut out = Vec::new();
        // Local file header at offset 0.
        out.extend_from_slice(&[0x50, 0x4B, 0x03, 0x04]);
        out.extend_from_slice(&[0_u8; 14]);
        out.extend_from_slice(&u32::MAX.to_le_bytes()); // comp_size sentinel must not fool CD scan!
        out.extend_from_slice(&0_u32.to_le_bytes());
        out.extend_from_slice(&(lfh_name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(lfh_name);

        let cd_offset = out.len() as u32;
        out.extend_from_slice(&[0x50, 0x4B, 0x01, 0x02]);
        out.extend_from_slice(&((creator_os << 8) | 20).to_le_bytes());
        out.extend_from_slice(&[0_u8; 22]);
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&[0_u8; 4]);
        out.extend_from_slice(&ext_attr.to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes()); // local_offset = 0
        out.extend_from_slice(name);
        let cd_size = (out.len() as u32) - cd_offset;

        // End of Central Directory (22 bytes).
        out.extend_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&1_u16.to_le_bytes());
        out.extend_from_slice(&1_u16.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out
    }

    #[test]
    fn zip_inspector_rejects_traversal_symlinks_and_mismatches() {
        let trav = build_minimal_zip(b"../escape", b"../escape", 3, 0o100644 << 16);
        assert!(inspect_zip_bytes(&trav, Path::new("bad.zip")).is_err());

        let unix_sym = build_minimal_zip(b"link", b"link", 3, 0o120777 << 16);
        assert!(inspect_zip_bytes(&unix_sym, Path::new("sym.zip")).is_err());

        let darwin_sym = build_minimal_zip(b"link", b"link", 19, 0o120777 << 16);
        assert!(inspect_zip_bytes(&darwin_sym, Path::new("macsym.zip")).is_err());

        let mismatch = build_minimal_zip(b"safe.txt", b"../evil", 3, 0o100644 << 16);
        assert!(inspect_zip_bytes(&mismatch, Path::new("mismatch.zip")).is_err());

        let ok = build_minimal_zip(b"bin/llama-server", b"bin/llama-server", 3, 0o100755 << 16);
        assert_eq!(
            inspect_zip_bytes(&ok, Path::new("ok.zip")).expect("valid zip"),
            vec![PathBuf::from("bin/llama-server")]
        );
    }

    #[test]
    fn tar_inspector_rejects_unsafe_types_and_parses_listing_paths() {
        // GNU long name ('L'), PAX ('x'), FIFO ('6') must be rejected.
        for typeflag in *b"12346LKxg" {
            let mut tar = build_test_tar(&[("ok", b"")]);
            tar[156] = typeflag;
            assert!(
                inspect_tar_bytes(&tar, Path::new("bad.tar")).is_err(),
                "expected rejection for tar typeflag {}",
                typeflag as char
            );
        }
        assert_eq!(
            extract_tar_listing_path("-rwxr-xr-x root/root 1234 2026-01-02 03:04 dir/my file.txt"),
            Some("dir/my file.txt")
        );
        assert_eq!(
            extract_tar_listing_path("-rwxr-xr-x  0 root wheel 1234 Jan 02 03:04 dir/my file.txt"),
            Some("dir/my file.txt")
        );
    }

    #[test]
    fn tar_inspector_rejects_traversal_and_checksum_mismatch_fails() {
        let bad_tar = build_test_tar(&[("../escape", b"nope")]);
        assert!(inspect_tar_bytes(&bad_tar, Path::new("bad.tar")).is_err());

        let tmp = TempDir::new().expect("tempdir");
        let good_tar = build_test_tar(&[("llama-server", b"#!/bin/sh\necho ok\n")]);
        let tar_path = tmp.path().join("good.tar");
        write_bytes_file(&tar_path, &good_tar).expect("write tar");
        assert!(verify_file_sha256(&tar_path, &"0".repeat(64), "cpu").is_err());
        let actual = compute_file_sha256(&tar_path).expect("sha256");
        assert!(verify_file_sha256(&tar_path, &actual, "cpu").is_ok());
    }

    #[tokio::test]
    async fn download_with_range_resume_and_install_tar() {
        let tmp = TempDir::new().expect("tempdir");
        let tar_bytes = build_test_tar(&[("llama-server", b"#!/bin/sh\nexit 0\n")]);
        let full_hash = hex_lower(&Sha256::digest(&tar_bytes));
        let split_at = tar_bytes.len() / 2;

        // Pre-seed `.part` file with first half so downloader sends `Range: bytes=<split_at>-`.
        let mgr = EngineManager::new(tmp.path().join("data"), tmp.path().join("cache"));
        let dl_dir = mgr.engines_dir().join("downloads");
        std::fs::create_dir_all(&dl_dir).expect("mkdir");
        let part_path = dl_dir.join("b12110-cpu.part");
        write_bytes_file(&part_path, &tar_bytes[..split_at]).expect("seed part");

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let seen_range: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let seen_clone = Arc::clone(&seen_range);
        let payload = tar_bytes.clone();

        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut req_buf = vec![0_u8; 4096];
                let n = sock.read(&mut req_buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                let mut offset = 0_usize;
                for line in req_str.lines() {
                    if let Some(rest) = line
                        .strip_prefix("range: bytes=")
                        .or_else(|| line.strip_prefix("Range: bytes="))
                    {
                        *seen_clone.lock().expect("lock") = Some(rest.trim().to_string());
                        if let Some(num) = rest.trim().strip_suffix('-') {
                            offset = num.parse().unwrap_or(0);
                        }
                    }
                }
                let slice = &payload[offset..];
                let hdr = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                    slice.len(),
                    offset,
                    payload.len() - 1,
                    payload.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(slice).await;
            }
        });

        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("client");
        let asset = EngineAsset {
            engine_version: "b12110".to_string(),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            backend: BackendKind::Cpu,
            url: format!("http://{addr}/engine.tar"),
            sha256: full_hash.clone(),
            size_bytes: tar_bytes.len() as u64,
            archive_format: ArchiveFormat::Tar,
            binaries: vec!["llama-server".to_string()],
        };
        let installed = install_asset(&mgr, &client, &asset)
            .await
            .expect("install asset with resume");
        assert_eq!(
            seen_range.lock().expect("lock").as_deref(),
            Some(&format!("{split_at}-")[..])
        );
        assert!(installed.server_binary.exists());
        assert_eq!(installed.sha256, full_hash);
    }
}
