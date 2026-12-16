//! Pure-Rust ZIP central-directory inspector, single-ROM streaming reader/cache
//! extractor, and safe local archive importer (`.zip` / `.gzla`).
//!
//! Uses only `flate2`, `sha2`, and `O_NOFOLLOW` file descriptors so stock TF2
//! cards (including GBK/Shift-JIS Chinese ROM filenames) are inspected and cached
//! read-only with strict zip-bomb and symlink protection.

use crate::apps::{self, open_nofollow};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// Maximum uncompressed size allowed for a single-ROM `.zip` inspection/extraction (64 MiB).
pub const MAX_ZIP_ROM_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum central directory size read into memory (16 MiB).
const MAX_CD_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum entries in a user-imported archive.
const MAX_IMPORT_ENTRIES: usize = 20_000;
/// Maximum total unpacked bytes for a user-imported archive (4 GiB).
const MAX_IMPORT_BYTES: u64 = 4 << 30;

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

#[derive(Clone, Debug)]
pub struct ZipEntryInfo {
    /// Raw entry name bytes from the central directory (may be UTF-8, ASCII, GBK, Shift-JIS, etc.).
    pub raw_name: Vec<u8>,
    /// Displayable UTF-8 entry name (lossy if raw bytes were non-UTF-8).
    pub display_name: String,
    pub method: u16,
    pub compressed: u64,
    pub uncompressed: u64,
    pub local_offset: u64,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub encrypted: bool,
    pub executable: bool,
}

impl ZipEntryInfo {
    /// Lowercase ASCII dot-prefixed extension of the basename (e.g. `".gba"`, `".nes"`), if any.
    /// Operates on the raw bytes after the last `/` or `\` so GBK/Shift-JIS prefixes are safe.
    pub fn ext_lower(&self) -> Option<String> {
        if self.is_dir {
            return None;
        }
        let base_start = self
            .raw_name
            .iter()
            .rposition(|&b| b == b'/' || b == b'\\')
            .map_or(0, |i| i + 1);
        let base = &self.raw_name[base_start..];
        let dot = base.iter().rposition(|&b| b == b'.')?;
        let ext = &base[dot..];
        if ext.len() < 2 || ext.len() > 16 || !ext[1..].iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
            return None;
        }
        Some(String::from_utf8_lossy(ext).to_ascii_lowercase())
    }

    /// Normalized relative POSIX path (for ASCII/UTF-8 entries like `zip_entries` checks).
    pub fn normalized_lower(&self) -> String {
        let s = self.display_name.replace('\\', "/");
        s.trim_start_matches("./").trim_end_matches('/').to_ascii_lowercase()
    }
}

/// Reads the ZIP central directory from `file` (seeking to the end only — zero decompression).
pub fn read_central_directory(file: &mut File) -> Result<Vec<ZipEntryInfo>, String> {
    let len = file.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    if len < 22 {
        return Err("not a zip archive".into());
    }
    let tail_len = len.min(22 + 0xffff);
    let mut tail = vec![0u8; tail_len as usize];
    file.seek(SeekFrom::Start(len - tail_len)).map_err(|e| e.to_string())?;
    file.read_exact(&mut tail).map_err(|e| e.to_string())?;
    let Some(eocd) = (0..=tail.len().saturating_sub(22)).rev().find(|&i| u32_at(&tail, i) == 0x0605_4b50) else {
        return Err("no zip end-of-central-directory record".into());
    };
    let e = &tail[eocd..];
    let (disk, cd_disk, count_here, count) = (u16_at(e, 4), u16_at(e, 6), u16_at(e, 8), u16_at(e, 10));
    let (cd_size, cd_offset) = (u32_at(e, 12) as u64, u32_at(e, 16) as u64);
    if disk != 0 || cd_disk != 0 || count_here != count {
        return Err("multi-disk zip archives are not supported".into());
    }
    if count == 0xffff || cd_size == 0xffff_ffff || cd_offset == 0xffff_ffff {
        return Err("ZIP64 is not supported".into());
    }
    if cd_size > MAX_CD_BYTES {
        return Err("zip central directory exceeds 16 MiB".into());
    }
    if cd_offset.checked_add(cd_size).is_none_or(|end| end > len) {
        return Err("truncated zip central directory".into());
    }
    let mut cd = vec![0u8; cd_size as usize];
    file.seek(SeekFrom::Start(cd_offset)).map_err(|e| e.to_string())?;
    file.read_exact(&mut cd).map_err(|e| e.to_string())?;

    let mut out = Vec::with_capacity(count as usize);
    let mut p = 0usize;
    for _ in 0..count {
        if p + 46 > cd.len() || u32_at(&cd, p) != 0x0201_4b50 {
            return Err("corrupt zip central directory header".into());
        }
        let made_by = u16_at(&cd, p + 4);
        let flags = u16_at(&cd, p + 8);
        let method = u16_at(&cd, p + 10);
        let compressed = u32_at(&cd, p + 20) as u64;
        let uncompressed = u32_at(&cd, p + 24) as u64;
        let name_len = u16_at(&cd, p + 28) as usize;
        let extra_len = u16_at(&cd, p + 30) as usize;
        let comment_len = u16_at(&cd, p + 32) as usize;
        let external = u32_at(&cd, p + 38);
        let local_offset = u32_at(&cd, p + 42) as u64;
        let end = p + 46 + name_len + extra_len + comment_len;
        if end > cd.len() {
            return Err("truncated zip entry header".into());
        }
        if compressed == 0xffff_ffff || uncompressed == 0xffff_ffff || local_offset == 0xffff_ffff {
            return Err("ZIP64 entry is not supported".into());
        }
        let raw_name = cd[p + 46..p + 46 + name_len].to_vec();
        p = end;
        let display_name = String::from_utf8_lossy(&raw_name).into_owned();
        let mode = if made_by >> 8 == 3 { external >> 16 } else { 0 };
        let file_type = mode & 0o170000;
        let is_symlink = file_type == 0o120000;
        let is_dir = raw_name.ends_with(b"/") || raw_name.ends_with(b"\\") || file_type == 0o040000;
        let encrypted = flags & 0x41 != 0;
        let executable = mode & 0o111 != 0;
        out.push(ZipEntryInfo {
            raw_name,
            display_name,
            method,
            compressed,
            uncompressed,
            local_offset,
            is_dir,
            is_symlink,
            encrypted,
            executable,
        });
    }
    Ok(out)
}

/// Checks whether a regular file (such as `Balatro.exe`, `.love`, `.pk3`) is a valid ZIP
/// containing all `required_entries` (case-insensitive normalized paths), reading only the
/// central directory with zero decompression.
pub fn has_zip_entries(path: &Path, required_entries: &[String]) -> bool {
    let Ok(mut file) = open_nofollow(path) else { return false };
    let Ok(entries) = read_central_directory(&mut file) else { return false };
    let names: BTreeSet<String> = entries
        .iter()
        .filter(|e| !e.is_dir && !e.is_symlink && !e.encrypted)
        .map(ZipEntryInfo::normalized_lower)
        .collect();
    required_entries
        .iter()
        .all(|want| names.contains(&want.replace('\\', "/").trim_start_matches("./").to_ascii_lowercase()))
}

/// Result of inspecting a `.zip` file for a single ROM matching one of `active_extensions`.
#[derive(Clone, Debug)]
pub struct SingleRomZipEntry {
    pub entry: ZipEntryInfo,
    pub ext_lower: String,
}

/// Inspects a `.zip` file's central directory for transparent single-ROM scanning.
///
/// Rejects:
/// - encrypted entries
/// - symlinks
/// - nested `.zip` archives
/// - missing or multiple regular files matching `active_extensions`
/// - unsupported compression methods (anything other than Stored=0 or Deflate=8)
/// - uncompressed size == 0 or > `MAX_ZIP_ROM_BYTES` (64 MiB zip-bomb protection)
pub fn find_single_rom_in_zip<F>(file: &mut File, is_active_ext: F) -> Result<Option<SingleRomZipEntry>, String>
where
    F: Fn(&str) -> bool,
{
    let entries = read_central_directory(file)?;
    let mut matched: Option<SingleRomZipEntry> = None;
    for entry in entries {
        if entry.encrypted {
            return Err("zip contains encrypted entry".into());
        }
        if entry.is_symlink {
            return Err("zip contains symbolic link".into());
        }
        if entry.is_dir {
            continue;
        }
        if let Some(ext) = entry.ext_lower() {
            if ext == ".zip" {
                return Err("zip contains nested .zip archive".into());
            }
            if is_active_ext(&ext) {
                if matched.is_some() {
                    // Multi-ROM archive: not a single-ROM zip.
                    return Ok(None);
                }
                if entry.method != 0 && entry.method != 8 {
                    return Err(format!("unsupported zip compression method {}", entry.method));
                }
                if entry.uncompressed == 0 || entry.uncompressed > MAX_ZIP_ROM_BYTES {
                    return Err(format!(
                        "zip ROM entry size {} exceeds limit ({} bytes)",
                        entry.uncompressed, MAX_ZIP_ROM_BYTES
                    ));
                }
                matched = Some(SingleRomZipEntry { entry, ext_lower: ext });
            }
        }
    }
    Ok(matched)
}

/// Positions `file` at the start of `entry`'s compressed data after checking its local header.
fn seek_to_entry_data(file: &mut File, entry: &ZipEntryInfo) -> Result<(), String> {
    let mut local = [0u8; 30];
    file.seek(SeekFrom::Start(entry.local_offset)).map_err(|e| e.to_string())?;
    file.read_exact(&mut local).map_err(|_| "damaged zip local header".to_string())?;
    if u32_at(&local, 0) != 0x0403_4b50 {
        return Err("invalid zip local header signature".into());
    }
    let name_len = u16_at(&local, 26) as usize;
    let extra_len = u16_at(&local, 28) as i64;
    let mut local_name = vec![0u8; name_len];
    file.read_exact(&mut local_name).map_err(|_| "damaged zip local name".to_string())?;
    if local_name != entry.raw_name {
        return Err("zip local header name differs from central directory".into());
    }
    file.seek(SeekFrom::Current(extra_len)).map_err(|e| e.to_string())?;
    Ok(())
}

/// Streams up to `max_bytes` from `entry` (without unpacking to disk), verifying decompression
/// stays within `MAX_ZIP_ROM_BYTES`.
pub fn read_zip_entry_prefix(file: &mut File, entry: &ZipEntryInfo, max_bytes: usize) -> Result<Vec<u8>, String> {
    if entry.encrypted || entry.is_symlink || entry.is_dir {
        return Err("forbidden zip entry type".into());
    }
    if entry.uncompressed > MAX_ZIP_ROM_BYTES {
        return Err("zip entry exceeds 64 MiB limit".into());
    }
    seek_to_entry_data(file, entry)?;
    let want = (max_bytes as u64).min(entry.uncompressed).min(MAX_ZIP_ROM_BYTES);
    let data = (&mut *file).take(entry.compressed);
    let mut out = Vec::with_capacity(want.min(65_536) as usize);
    if entry.method == 8 {
        flate2::read::DeflateDecoder::new(data)
            .take(want)
            .read_to_end(&mut out)
            .map_err(|e| format!("zip inflate error: {e}"))?;
    } else if entry.method == 0 {
        data.take(want)
            .read_to_end(&mut out)
            .map_err(|e| format!("zip read error: {e}"))?;
    } else {
        return Err(format!("unsupported compression method {}", entry.method));
    }
    Ok(out)
}

/// Streams the full `entry` to compute its SHA-256 while strictly enforcing `MAX_ZIP_ROM_BYTES`
/// and verifying the actual decompressed byte count matches `entry.uncompressed`.
pub fn sha256_zip_entry(file: &mut File, entry: &ZipEntryInfo) -> Result<String, String> {
    if entry.encrypted || entry.is_symlink || entry.is_dir {
        return Err("forbidden zip entry type".into());
    }
    if entry.uncompressed > MAX_ZIP_ROM_BYTES {
        return Err("zip entry exceeds 64 MiB limit".into());
    }
    seek_to_entry_data(file, entry)?;
    let cap = entry.uncompressed.min(MAX_ZIP_ROM_BYTES);
    let data = (&mut *file).take(entry.compressed);
    let mut reader: Box<dyn Read> = if entry.method == 8 {
        Box::new(flate2::read::DeflateDecoder::new(data).take(cap + 1))
    } else if entry.method == 0 {
        Box::new(data.take(cap + 1))
    } else {
        return Err(format!("unsupported compression method {}", entry.method));
    };
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("zip inflate error: {e}"))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > MAX_ZIP_ROM_BYTES || total > entry.uncompressed {
            return Err("zip bomb detected: decompressed bytes exceed declared/64 MiB limit".into());
        }
        hasher.update(&buf[..n]);
    }
    if total != entry.uncompressed {
        return Err("zip entry decompressed size mismatch".into());
    }
    Ok(apps::hex(&hasher.finalize()))
}

/// Stream-extracts `entry` from `zip_path` to `dest_path` atomically, enforcing the 64 MiB
/// decompressed byte cap, `O_NOFOLLOW` source open, and `0644` permissions (`root` when root).
pub fn extract_zip_entry_to_file(
    zip_path: &Path,
    entry: &ZipEntryInfo,
    dest_path: &Path,
) -> Result<u64, String> {
    if entry.encrypted || entry.is_symlink || entry.is_dir {
        return Err("forbidden zip entry type".into());
    }
    if entry.uncompressed == 0 || entry.uncompressed > MAX_ZIP_ROM_BYTES {
        return Err(format!(
            "zip entry size {} exceeds 64 MiB limit",
            entry.uncompressed
        ));
    }
    let mut file = open_nofollow(zip_path).map_err(|e| format!("{}: {e}", zip_path.display()))?;
    seek_to_entry_data(&mut file, entry)?;

    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let tmp = dest_path.with_extension(format!("tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);

    let extract_res = (|| -> Result<u64, String> {
        let mut out = File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
        let cap = entry.uncompressed.min(MAX_ZIP_ROM_BYTES);
        let data = (&mut file).take(entry.compressed);
        let mut reader: Box<dyn Read> = if entry.method == 8 {
            Box::new(flate2::read::DeflateDecoder::new(data).take(cap + 1))
        } else if entry.method == 0 {
            Box::new(data.take(cap + 1))
        } else {
            return Err(format!("unsupported compression method {}", entry.method));
        };
        let mut buf = vec![0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let n = reader.read(&mut buf).map_err(|e| format!("zip inflate error: {e}"))?;
            if n == 0 {
                break;
            }
            total += n as u64;
            if total > MAX_ZIP_ROM_BYTES || total > entry.uncompressed {
                return Err("zip bomb detected: decompressed bytes exceed limit".into());
            }
            out.write_all(&buf[..n]).map_err(|e| format!("{}: {e}", tmp.display()))?;
        }
        if total != entry.uncompressed {
            return Err("zip entry decompressed size mismatch".into());
        }
        out.sync_all().map_err(|e| format!("{}: {e}", tmp.display()))?;
        #[cfg(unix)]
        {
            if crate::accounts::is_root() {
                let _ = std::os::unix::fs::lchown(&tmp, Some(0), Some(0));
            }
            crate::accounts::set_mode(&tmp, 0o644).map_err(|e| format!("{}: {e}", tmp.display()))?;
        }
        fs::rename(&tmp, dest_path).map_err(|e| format!("{}: {e}", dest_path.display()))?;
        let _ = crate::sync_parent_dir(dest_path);
        Ok(total)
    })();

    if extract_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    extract_res
}

/// Safely unpacks a user-imported `.zip` or `.gzla` archive into `dest_dir` with `0755`/`0644`
/// permissions (root-owned when running as root), rejecting symlinks, path traversal, encryption,
/// and zip bombs (> 4 GiB or > 20,000 entries). For `.gzla` archives, root `asset.json` and
/// `CHECKSUMS` metadata files are omitted from the unpacked data directory.
pub fn unpack_user_archive(archive_path: &Path, dest_dir: &Path) -> Result<(usize, u64), String> {
    let mut file = open_nofollow(archive_path).map_err(|e| format!("{}: {e}", archive_path.display()))?;
    let entries = read_central_directory(&mut file)?;
    if entries.is_empty() {
        return Err("archive is empty".into());
    }
    if entries.len() > MAX_IMPORT_ENTRIES {
        return Err(format!("archive exceeds {MAX_IMPORT_ENTRIES} entries"));
    }
    let is_gzla = archive_path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("gzla"));
    let mut total_expected = 0u64;
    let mut seen = BTreeSet::new();
    for entry in &entries {
        if entry.encrypted {
            return Err("archive contains encrypted files".into());
        }
        if entry.is_symlink {
            return Err("archive contains symbolic links".into());
        }
        if !entry.is_dir && entry.method != 0 && entry.method != 8 {
            return Err(format!("unsupported compression method {}", entry.method));
        }
        let rel = entry.display_name.replace('\\', "/");
        let rel = rel.trim_end_matches('/');
        if rel.is_empty() {
            continue;
        }
        if let Some(problem) = apps::name_problem(rel) {
            return Err(format!("invalid archive entry {rel:?}: {problem}"));
        }
        if !seen.insert(rel.to_ascii_lowercase()) {
            return Err(format!("duplicate archive entry {rel:?}"));
        }
        total_expected = total_expected
            .checked_add(entry.uncompressed)
            .filter(|&n| n <= MAX_IMPORT_BYTES)
            .ok_or_else(|| "archive unpacks to more than 4 GiB".to_string())?;
    }

    let parent = dest_dir.parent().ok_or("invalid destination directory")?;
    fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    let stage = parent.join(format!(
        ".import-{}-{}",
        dest_dir.file_name().and_then(|n| n.to_str()).unwrap_or("slot"),
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage).map_err(|e| format!("{}: {e}", stage.display()))?;

    let res = (|| -> Result<(usize, u64), String> {
        let mut files_count = 0usize;
        let mut written_total = 0u64;
        for entry in &entries {
            let rel = entry.display_name.replace('\\', "/");
            let rel = rel.trim_end_matches('/');
            if rel.is_empty() {
                continue;
            }
            if is_gzla && (rel == apps::ASSET_META || rel == apps::CHECKSUMS) {
                continue;
            }
            let target = stage.join(rel);
            if entry.is_dir {
                fs::create_dir_all(&target).map_err(|e| format!("{}: {e}", target.display()))?;
                continue;
            }
            if let Some(p) = target.parent() {
                fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))?;
            }
            seek_to_entry_data(&mut file, entry)?;
            let mut out = File::create(&target).map_err(|e| format!("{}: {e}", target.display()))?;
            let data = (&mut file).take(entry.compressed);
            let mut reader: Box<dyn Read> = if entry.method == 8 {
                Box::new(flate2::read::DeflateDecoder::new(data).take(entry.uncompressed + 1))
            } else {
                Box::new(data.take(entry.uncompressed + 1))
            };
            let copied = io::copy(&mut reader, &mut out).map_err(|e| format!("{rel}: {e}"))?;
            if copied != entry.uncompressed {
                return Err(format!("{rel}: decompressed size mismatch"));
            }
            written_total = written_total
                .checked_add(copied)
                .filter(|&n| n <= MAX_IMPORT_BYTES)
                .ok_or_else(|| "archive unpacks to more than 4 GiB".to_string())?;
            out.sync_all().map_err(|e| format!("{}: {e}", target.display()))?;
            files_count += 1;
        }
        // Apply strict read-only data permissions (`root 0755/0644`, never executable).
        enforce_read_only_tree(&stage)?;
        if dest_dir.exists() {
            let old = parent.join(format!(
                ".old-import-{}-{}",
                dest_dir.file_name().and_then(|n| n.to_str()).unwrap_or("slot"),
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&old);
            fs::rename(dest_dir, &old).map_err(|e| format!("{}: {e}", dest_dir.display()))?;
            if let Err(e) = fs::rename(&stage, dest_dir) {
                let _ = fs::rename(&old, dest_dir);
                return Err(format!("{}: {e}", dest_dir.display()));
            }
            let _ = fs::remove_dir_all(&old);
        } else {
            fs::rename(&stage, dest_dir).map_err(|e| format!("{}: {e}", dest_dir.display()))?;
        }
        let _ = crate::sync_dir(parent);
        Ok((files_count, written_total))
    })();

    if res.is_err() {
        let _ = fs::remove_dir_all(&stage);
    }
    res
}

/// Recursively sets directories to `0755` and regular files to `0644` (and owner `0:0` when root)
/// without following symlinks.
pub fn enforce_read_only_tree(root: &Path) -> Result<(), String> {
    fn walk(path: &Path) -> Result<(), String> {
        let meta = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!("refusing symlink in user-assets: {}", path.display()));
        }
        #[cfg(unix)]
        if crate::accounts::is_root() {
            let _ = std::os::unix::fs::lchown(path, Some(0), Some(0));
        }
        if meta.file_type().is_dir() {
            crate::accounts::set_mode(path, 0o755).map_err(|e| format!("{}: {e}", path.display()))?;
            for entry in fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))? {
                let entry = entry.map_err(|e| format!("{}: {e}", path.display()))?;
                walk(&entry.path())?;
            }
        } else if meta.file_type().is_file() {
            crate::accounts::set_mode(path, 0o644).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        Ok(())
    }
    walk(root)
}
