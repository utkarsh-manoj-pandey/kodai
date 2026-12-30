//! Streaming engine asset downloader (with HTTP Range resume), SHA-256 verifier,
//! and zip-slip-hardened archive unpacker.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use futures_util::StreamExt;
use reqwest::header::{CONTENT_RANGE, RANGE};
use sha2::{Digest, Sha256};
use sysinfo::Disks;
use tokio::io::AsyncWriteExt;

use crate::error::EngineError;
use crate::manifest::{
    find_binary_in_dir, ArchiveFormat, EngineAsset, EngineManager, InstalledEngine,
};

/// Maximum bytes read into memory per streaming SHA-256 / file-copy chunk.
const IO_CHUNK_BYTES: usize = 64 * 1024;

/// Maximum archive size inspected fully in RAM before falling back to listing command (4 MiB).
const MAX_ZIP_INSPECT_BYTES: usize = 4 * 1024 * 1024;
/// Idle timeout between streaming download chunks.
const DOWNLOAD_CHUNK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Validate a single archive entry path against zip-slip / traversal / absolute paths.
pub fn validate_archive_entry_path(raw: &str, archive: &Path) -> Result<PathBuf, EngineError> {
    if raw.is_empty() {
        return Err(EngineError::UnsafeArchiveEntry {
            archive: archive.to_path_buf(),
            entry: raw.to_string(),
            reason: "empty entry path".to_string(),
        });
    }
    if raw.contains('\0') {
        return Err(EngineError::UnsafeArchiveEntry {
            archive: archive.to_path_buf(),
            entry: raw.to_string(),
            reason: "NUL byte in entry path".to_string(),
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
    // Reject Windows drive-letter prefixes such as `C:foo` or `C:/foo`.
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(EngineError::UnsafeArchiveEntry {
            archive: archive.to_path_buf(),
            entry: raw.to_string(),
            reason: "Windows drive prefix inside archive".to_string(),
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

/// Inspect raw ZIP bytes for zip-slip (`..`, absolute, drive prefixes) and Unix symlinks
/// across Local File Headers (`PK\x03\x04`) and Central Directory Headers (`PK\x01\x02`).
pub fn inspect_zip_bytes(data: &[u8], archive_label: &Path) -> Result<Vec<PathBuf>, EngineError> {
    let mut entries = Vec::new();
    let mut i = 0_usize;
    let mut saw_header = false;

    while i + 4 <= data.len() {
        if data[i..i + 4] == [0x50, 0x4B, 0x03, 0x04] {
            // Local file header: min 30 bytes
            if i + 30 > data.len() {
                return Err(EngineError::UnsafeArchiveEntry {
                    archive: archive_label.to_path_buf(),
                    entry: "<truncated-local-header>".to_string(),
                    reason: "truncated ZIP local file header".to_string(),
                });
            }
            saw_header = true;
            let name_len = u16::from_le_bytes([data[i + 26], data[i + 27]]) as usize;
            let extra_len = u16::from_le_bytes([data[i + 28], data[i + 29]]) as usize;
            let name_start = i + 30;
            let name_end = name_start.saturating_add(name_len);
            if name_end > data.len() {
                return Err(EngineError::UnsafeArchiveEntry {
                    archive: archive_label.to_path_buf(),
                    entry: "<truncated-name>".to_string(),
                    reason: "truncated ZIP filename".to_string(),
                });
            }
            let name = String::from_utf8_lossy(&data[name_start..name_end]);
            let clean = validate_archive_entry_path(&name, archive_label)?;
            if !clean.as_os_str().is_empty() {
                entries.push(clean);
            }
            let comp_size =
                u32::from_le_bytes([data[i + 18], data[i + 19], data[i + 20], data[i + 21]])
                    as usize;
            let next = name_end.saturating_add(extra_len).saturating_add(comp_size);
            if next <= i {
                break;
            }
            i = next.min(data.len());
            continue;
        }
        if data[i..i + 4] == [0x50, 0x4B, 0x01, 0x02] {
            // Central directory header: min 46 bytes
            if i + 46 > data.len() {
                return Err(EngineError::UnsafeArchiveEntry {
                    archive: archive_label.to_path_buf(),
                    entry: "<truncated-cd-header>".to_string(),
                    reason: "truncated ZIP central directory header".to_string(),
                });
            }
            saw_header = true;
            let version_made_by = u16::from_le_bytes([data[i + 4], data[i + 5]]);
            let ext_attr =
                u32::from_le_bytes([data[i + 38], data[i + 39], data[i + 40], data[i + 41]]);
            let name_len = u16::from_le_bytes([data[i + 28], data[i + 29]]) as usize;
            let extra_len = u16::from_le_bytes([data[i + 30], data[i + 31]]) as usize;
            let comment_len = u16::from_le_bytes([data[i + 32], data[i + 33]]) as usize;
            let name_start = i + 46;
            let name_end = name_start.saturating_add(name_len);
            if name_end > data.len() {
                return Err(EngineError::UnsafeArchiveEntry {
                    archive: archive_label.to_path_buf(),
                    entry: "<truncated-cd-name>".to_string(),
                    reason: "truncated ZIP central directory filename".to_string(),
                });
            }
            let name = String::from_utf8_lossy(&data[name_start..name_end]);
            // Reject Unix symlinks (`creator_os == 3` and mode `0o120000`).
            if (version_made_by >> 8) == 3 && ((ext_attr >> 16) & 0o170000) == 0o120000 {
                return Err(EngineError::UnsafeArchiveEntry {
                    archive: archive_label.to_path_buf(),
                    entry: name.into_owned(),
                    reason: "symlink entry inside ZIP archive".to_string(),
                });
            }
            let clean = validate_archive_entry_path(&name, archive_label)?;
            if !clean.as_os_str().is_empty() && !entries.contains(&clean) {
                entries.push(clean);
            }
            let next = name_end
                .saturating_add(extra_len)
                .saturating_add(comment_len);
            if next <= i {
                break;
            }
            i = next.min(data.len());
            continue;
        }
        i += 1;
    }

    if !saw_header {
        return Err(EngineError::UnsafeArchiveEntry {
            archive: archive_label.to_path_buf(),
            entry: "<invalid-zip>".to_string(),
            reason: "missing ZIP local/central headers".to_string(),
        });
    }
    Ok(entries)
}

/// Inspect an uncompressed POSIX/ustar TAR byte slice for path traversal and unsafe link entries.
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
        if matches!(typeflag, b'1' | b'2' | b'3' | b'4') {
            return Err(EngineError::UnsafeArchiveEntry {
                archive: archive_label.to_path_buf(),
                entry: full_name,
                reason: "symlink, hardlink, or device entry inside TAR archive".to_string(),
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
                entry: full_name,
                reason: "invalid octal size in TAR header".to_string(),
            }
        })?;
        let data_blocks = size.div_ceil(512) * 512;
        offset = offset.saturating_add(512).saturating_add(data_blocks);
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
            if meta.len() as usize <= MAX_ZIP_INSPECT_BYTES {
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
            if meta.len() as usize <= MAX_ZIP_INSPECT_BYTES {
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
    let out = match format {
        ArchiveFormat::TarGz => Command::new("tar").arg("-tvzf").arg(archive).output(),
        ArchiveFormat::Tar => Command::new("tar").arg("-tvf").arg(archive).output(),
        ArchiveFormat::Zip => {
            if cfg!(any(windows, target_os = "macos")) {
                Command::new("tar").arg("-tvf").arg(archive).output()
            } else {
                Command::new("unzip")
                    .arg("-Z")
                    .arg("-l")
                    .arg(archive)
                    .output()
            }
        }
    }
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
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("Archive:")
            || trimmed.starts_with("Length")
            || trimmed.starts_with("----")
            || is_unzip_summary_line(trimmed)
        {
            continue;
        }
        // `tar -tvf` and `unzip -Z -l` start permissions with `l` for symlinks.
        if trimmed.starts_with('l') || trimmed.starts_with('h') {
            return Err(EngineError::UnsafeArchiveEntry {
                archive: archive.to_path_buf(),
                entry: trimmed.to_string(),
                reason: "symlink or hardlink entry in archive".to_string(),
            });
        }
        if let Some(entry_path) = trimmed.split_whitespace().last() {
            // If `tar -tvf` shows `a -> b`, reject link arrows too.
            if trimmed.contains(" -> ") {
                return Err(EngineError::UnsafeArchiveEntry {
                    archive: archive.to_path_buf(),
                    entry: trimmed.to_string(),
                    reason: "symlink/hardlink target inside archive".to_string(),
                });
            }
            validate_archive_entry_path(entry_path, archive)?;
        }
    }
    Ok(())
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
    let staging = parent.join(format!(
        ".staging-{}",
        dest_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("engine")
    ));
    if staging.exists() {
        std::fs::remove_dir_all(&staging).map_err(|source| EngineError::Io {
            op: "clean stale staging dir",
            source,
        })?;
    }
    std::fs::create_dir_all(&staging).map_err(|source| EngineError::Io {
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
    .map_err(|source| EngineError::Io {
        op: "run archive extractor",
        source,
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
        ".backup-{}",
        dest_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("engine")
    ));
    if backup.exists() {
        let _ = std::fs::remove_dir_all(&backup);
    }
    let had_existing = dest_dir.exists();
    if had_existing {
        std::fs::rename(dest_dir, &backup).map_err(|source| EngineError::Io {
            op: "backup existing install dir",
            source,
        })?;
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

/// Verify SHA-256 checksum of `path` against `expected_hex`.
pub fn verify_file_sha256(
    path: &Path,
    expected_hex: &str,
    backend_label: &str,
) -> Result<(), EngineError> {
    let expected = expected_hex.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(EngineError::ChecksumMismatch {
            backend: backend_label.to_string(),
            expected: expected_hex.to_string(),
            actual: "invalid or unpinned sha256 in manifest".to_string(),
        });
    }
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

/// Check available disk space at `path` (or closest existing ancestor).
pub fn check_disk_space(path: &Path, required_bytes: u64) -> Result<(), EngineError> {
    if required_bytes == 0 {
        return Ok(());
    }
    let mut probe = path;
    while !probe.exists() {
        match probe.parent() {
            Some(p) => probe = p,
            None => break,
        }
    }
    let disks = Disks::new_with_refreshed_list();
    let mut best_mount_len = 0_usize;
    let mut best_avail: Option<u64> = None;
    for disk in &disks {
        let mount = disk.mount_point();
        if probe.starts_with(mount) {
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
    }
    Ok(())
}

/// Download `url` to `dest_path` using a `.part` file and HTTP `Range` resume when supported.
pub async fn download_with_resume(
    client: &reqwest::Client,
    url: &str,
    dest_path: &Path,
    expected_bytes: u64,
) -> Result<(), EngineError> {
    if let Some(parent) = dest_path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| EngineError::Io {
            op: "create download directory",
            source,
        })?;
    }
    // Require space for both archive download and unpacked binaries.
    check_disk_space(dest_path, expected_bytes.saturating_mul(2))?;

    let part_path = dest_path.with_extension("part");
    let existing_len = std::fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);

    let mut req = client.get(url);
    if existing_len > 0 {
        req = req.header(RANGE, format!("bytes={existing_len}-"));
    }

    let resp = req.send().await.map_err(|err| EngineError::Download {
        url: url.to_string(),
        reason: err.to_string(),
    })?;

    let status = resp.status();
    if status.as_u16() == 416 && expected_bytes > 0 && existing_len == expected_bytes {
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

    let append = status.as_u16() == 206
        && resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|cr| cr.starts_with(&format!("bytes {existing_len}-")));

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
    drop(out_file);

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
    verify_file_sha256(&archive_path, &asset.sha256, asset.backend.as_str())?;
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

    let entry = InstalledEngine {
        version: asset.engine_version.clone(),
        backend: asset.backend,
        install_dir,
        server_binary,
        sha256: asset.sha256.clone(),
    };
    mgr.register_installed(entry.clone())?;
    Ok(entry)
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
        perms.set_mode(perms.mode() | 0o755);
        std::fs::set_permissions(path, perms).map_err(|source| EngineError::Io {
            op: "chmod +x installed binary",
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
            "dir\\file",
            "bad\0name",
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

    #[test]
    fn zip_inspector_rejects_traversal_and_symlinks() {
        // Minimal ZIP local header with `../escape`
        let name = b"../escape";
        let mut zip_bad = Vec::new();
        zip_bad.extend_from_slice(&[0x50, 0x4B, 0x03, 0x04]);
        zip_bad.extend_from_slice(&[0_u8; 22]);
        zip_bad.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip_bad.extend_from_slice(&0_u16.to_le_bytes());
        zip_bad.extend_from_slice(name);
        assert!(inspect_zip_bytes(&zip_bad, Path::new("bad.zip")).is_err());

        // Minimal ZIP central directory header with Unix symlink mode (0o120777)
        let ok_name = b"link";
        let mut cd = Vec::new();
        cd.extend_from_slice(&[0x50, 0x4B, 0x01, 0x02]);
        cd.extend_from_slice(&((3_u16 << 8) | 20).to_le_bytes()); // version made by: Unix (3)
        cd.extend_from_slice(&[0_u8; 22]);
        cd.extend_from_slice(&(ok_name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0_u16.to_le_bytes());
        cd.extend_from_slice(&0_u16.to_le_bytes());
        cd.extend_from_slice(&[0_u8; 4]);
        let ext_attr: u32 = 0o120777 << 16;
        cd.extend_from_slice(&ext_attr.to_le_bytes());
        cd.extend_from_slice(&[0_u8; 4]);
        cd.extend_from_slice(ok_name);
        assert!(inspect_zip_bytes(&cd, Path::new("sym.zip")).is_err());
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
