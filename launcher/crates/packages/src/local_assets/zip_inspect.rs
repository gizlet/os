//! Pure-Rust ZIP central-directory inspector, single-ROM streaming reader/cache
//! extractor, and safe local archive importer (`.zip` / `.gzla`).
//!
//! Uses only `flate2`, `sha2`, `encoding_rs`, and `O_NOFOLLOW` file descriptors so
//! stock TF2 cards (including GBK/Shift-JIS Chinese/Japanese ROM filenames) are
//! inspected and cached read-only with strict zip-bomb and symlink protection.

use crate::apps::{self, open_nofollow};
use base64::Engine as _;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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

/// Parses an Info-ZIP Unicode Path Extra Field (`0x7075`, APPNOTE 4.6.9) when its
/// version is `1`, its stored CRC32 matches `raw_name`, and its payload is valid UTF-8.
fn parse_unicode_path_extra(extra: &[u8], raw_name: &[u8]) -> Option<String> {
    let mut pos = 0usize;
    while pos + 4 <= extra.len() {
        let id = u16_at(extra, pos);
        let len = u16_at(extra, pos + 2) as usize;
        let data_start = pos + 4;
        let data_end = data_start.checked_add(len)?;
        if data_end > extra.len() {
            break;
        }
        if id == 0x7075 && len >= 5 && extra[data_start] == 1 {
            let expected_crc = u32_at(extra, data_start + 1);
            let mut crc = flate2::Crc::new();
            crc.update(raw_name);
            if crc.sum() == expected_crc {
                if let Ok(utf8) = std::str::from_utf8(&extra[data_start + 5..data_end]) {
                    return Some(utf8.to_owned());
                }
            }
        }
        pos = data_end;
    }
    None
}

/// Counts two-byte sequences falling in the GB2312 primary plane (`0xA1..=0xF7` × `0xA1..=0xFE`).
fn gb2312_primary_count(raw: &[u8]) -> usize {
    let mut count = 0usize;
    let mut i = 0usize;
    while i < raw.len() {
        let b = raw[i];
        if b < 0x80 {
            i += 1;
        } else if i + 1 < raw.len() {
            let b2 = raw[i + 1];
            if (0xA1..=0xF7).contains(&b) && (0xA1..=0xFE).contains(&b2) {
                count += 1;
            }
            i += 2;
        } else {
            break;
        }
    }
    count
}

/// Counts two-byte sequences falling in the Shift-JIS JIS X 0208 primary plane
/// (`0x81..=0x9F` × `0x40..=0x7E | 0x80..=0xFC`, covering kana, punctuation, and Level 1 kanji),
/// stepping single-byte halfwidth katakana (`0xA1..=0xDF`) by 1 byte.
fn sjis_primary_count(raw: &[u8]) -> usize {
    let mut count = 0usize;
    let mut i = 0usize;
    while i < raw.len() {
        let b = raw[i];
        if b < 0x80 || (0xA1..=0xDF).contains(&b) {
            i += 1;
        } else if i + 1 < raw.len() {
            let b2 = raw[i + 1];
            if (0x81..=0x9F).contains(&b)
                && ((0x40..=0x7E).contains(&b2) || (0x80..=0xFC).contains(&b2))
            {
                count += 1;
            }
            i += 2;
        } else {
            break;
        }
    }
    count
}

/// Decodes a ZIP central-directory member name according to PKWARE APPNOTE & legacy CJK conventions:
/// 1. Bit 11 (`0x0800`, Language Encoding Flag) -> UTF-8.
/// 2. Info-ZIP `0x7075` Unicode Path Extra Field with matching `CRC32(raw_name)` -> UTF-8.
/// 3. Valid UTF-8 without bit 11 (ASCII and modern Unix/macOS tools) -> UTF-8.
/// 4. Lossless `GB18030` (GBK/CP936 superset) vs `SHIFT_JIS`, disambiguating dual matches by
///    GB2312 vs JIS X 0208 primary-plane pair count.
/// 5. Final fallback -> `String::from_utf8_lossy`.
fn decode_zip_entry_name(raw_name: &[u8], flags: u16, extra: &[u8]) -> String {
    if flags & 0x0800 != 0 {
        return String::from_utf8_lossy(raw_name).into_owned();
    }
    if let Some(unicode_path) = parse_unicode_path_extra(extra, raw_name) {
        return unicode_path;
    }
    if let Ok(utf8) = std::str::from_utf8(raw_name) {
        return utf8.to_owned();
    }
    let gbk = encoding_rs::GB18030.decode_without_bom_handling_and_without_replacement(raw_name);
    let sjis = encoding_rs::SHIFT_JIS.decode_without_bom_handling_and_without_replacement(raw_name);
    match (gbk, sjis) {
        (Some(g), None) => g.into_owned(),
        (None, Some(s)) => s.into_owned(),
        (Some(g), Some(s)) => {
            if sjis_primary_count(raw_name) > gb2312_primary_count(raw_name) {
                s.into_owned()
            } else {
                g.into_owned()
            }
        }
        (None, None) => String::from_utf8_lossy(raw_name).into_owned(),
    }
}

#[derive(Clone, Debug)]
pub struct ZipEntryInfo {
    /// Raw entry name bytes from the central directory (may be UTF-8, ASCII, GBK, Shift-JIS, etc.).
    pub raw_name: Vec<u8>,
    /// Displayable UTF-8 entry name (decoded from UTF-8, Info-ZIP `0x7075`, GB18030/GBK, or Shift-JIS).
    pub display_name: String,
    pub method: u16,
    pub crc32: u32,
    pub compressed: u64,
    pub uncompressed: u64,
    pub local_offset: u64,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub encrypted: bool,
    pub executable: bool,
}

impl ZipEntryInfo {
    /// Base64-encoded raw central-directory member name bytes whenever `raw_name`
    /// is not byte-identical to `display_name` (e.g. legacy GBK/Shift-JIS entries
    /// or entries carrying an Info-ZIP `0x7075` Unicode Path extra field).
    pub fn raw_name_b64(&self) -> Option<String> {
        if self.display_name.as_bytes() == self.raw_name.as_slice() {
            None
        } else {
            Some(base64::engine::general_purpose::STANDARD.encode(&self.raw_name))
        }
    }

    /// Lowercase ASCII dot-prefixed extension of the basename (e.g. `".gba"`, `".nes"`), if any.
    /// Operates on the decoded UTF-8 `display_name` so GBK/Shift-JIS `0x5C` trail bytes
    /// (e.g. `ソ`, `能`, `表`) are never misread as backslash path separators.
    pub fn ext_lower(&self) -> Option<String> {
        if self.is_dir {
            return None;
        }
        let base = self.display_name.rsplit(['/', '\\']).next().unwrap_or(&self.display_name);
        let dot = base.rfind('.')?;
        let ext = &base[dot..];
        if ext.len() < 2
            || ext.len() > 16
            || !ext[1..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return None;
        }
        Some(ext.to_ascii_lowercase())
    }

    /// Lowercase ASCII two-segment dot-prefixed extension (e.g. `".p8.png"`), if any.
    pub fn two_dot_ext_lower(&self) -> Option<String> {
        if self.is_dir {
            return None;
        }
        let base = self.display_name.rsplit(['/', '\\']).next().unwrap_or(&self.display_name);
        let last_dot = base.rfind('.')?;
        let prev_dot = base[..last_dot].rfind('.')?;
        let ext = &base[prev_dot..];
        if ext.len() < 4
            || ext.len() > 24
            || !ext[1..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        {
            return None;
        }
        Some(ext.to_ascii_lowercase())
    }

    /// Normalized relative POSIX path (for ASCII/UTF-8 entries like `zip_entries` checks).
    pub fn normalized_lower(&self) -> String {
        let s = self.display_name.replace('\\', "/");
        s.trim_start_matches("./").trim_end_matches('/').to_ascii_lowercase()
    }
}

/// Reads the ZIP central directory from `file` (seeking to the end only — zero decompression).
///
/// Fast path reads only the final 512 bytes first (fitting both EOCD and central directory
/// for nearly all single-ROM `.zip` archives in a single disk read), falling back to the full
/// 64 KiB EOCD search window only when a long archive comment is present.
pub fn read_central_directory(file: &mut File) -> Result<Vec<ZipEntryInfo>, String> {
    let len = file.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    if len < 22 {
        return Err("not a zip archive".into());
    }
    let fast_len = len.min(512);
    let mut tail_start = len - fast_len;
    let mut tail = vec![0u8; fast_len as usize];
    file.seek(SeekFrom::Start(tail_start)).map_err(|e| e.to_string())?;
    file.read_exact(&mut tail).map_err(|e| e.to_string())?;
    let eocd = match (0..=tail.len().saturating_sub(22))
        .rev()
        .find(|&i| u32_at(&tail, i) == 0x0605_4b50)
    {
        Some(pos) => pos,
        None if len > fast_len => {
            let full_len = len.min(22 + 0xffff);
            tail_start = len - full_len;
            tail.resize(full_len as usize, 0);
            file.seek(SeekFrom::Start(tail_start)).map_err(|e| e.to_string())?;
            file.read_exact(&mut tail).map_err(|e| e.to_string())?;
            (0..=tail.len().saturating_sub(22))
                .rev()
                .find(|&i| u32_at(&tail, i) == 0x0605_4b50)
                .ok_or_else(|| "no zip end-of-central-directory record".to_string())?
        }
        None => return Err("no zip end-of-central-directory record".into()),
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
    let cd_end = cd_offset
        .checked_add(cd_size)
        .filter(|&end| end <= len)
        .ok_or_else(|| "truncated zip central directory".to_string())?;
    let owned_cd;
    let cd: &[u8] = if cd_offset >= tail_start && cd_end <= len {
        let start = (cd_offset - tail_start) as usize;
        let end = start + cd_size as usize;
        &tail[start..end]
    } else {
        owned_cd = {
            let mut buf = vec![0u8; cd_size as usize];
            file.seek(SeekFrom::Start(cd_offset)).map_err(|e| e.to_string())?;
            file.read_exact(&mut buf).map_err(|e| e.to_string())?;
            buf
        };
        &owned_cd
    };

    let mut out = Vec::with_capacity(count as usize);
    let mut p = 0usize;
    for _ in 0..count {
        if p + 46 > cd.len() || u32_at(&cd, p) != 0x0201_4b50 {
            return Err("corrupt zip central directory header".into());
        }
        let made_by = u16_at(&cd, p + 4);
        let flags = u16_at(&cd, p + 8);
        let method = u16_at(&cd, p + 10);
        let crc32 = u32_at(&cd, p + 16);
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
        let name_start = p + 46;
        let extra_start = name_start + name_len;
        let raw_name = cd[name_start..extra_start].to_vec();
        let extra = &cd[extra_start..extra_start + extra_len];
        p = end;
        let display_name = decode_zip_entry_name(&raw_name, flags, extra);
        let mode = if made_by >> 8 == 3 { external >> 16 } else { 0 };
        let file_type = mode & 0o170000;
        let is_symlink = file_type == 0o120000;
        let is_dir = display_name.ends_with('/') || display_name.ends_with('\\') || file_type == 0o040000;
        let encrypted = flags & 0x41 != 0;
        let executable = mode & 0o111 != 0;
        out.push(ZipEntryInfo {
            raw_name,
            display_name,
            method,
            crc32,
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

/// Inspects an already-parsed central directory for transparent single-ROM scanning.
///
/// Rejects:
/// - encrypted entries
/// - symlinks
/// - nested `.zip` archives
/// - missing or multiple regular files matching `active_extensions`
/// - unsupported compression methods (anything other than Stored=0 or Deflate=8)
/// - uncompressed size == 0 or > `MAX_ZIP_ROM_BYTES` (64 MiB zip-bomb protection)
pub fn find_single_rom_in_entries<F>(
    entries: &[ZipEntryInfo],
    is_active_ext: F,
) -> Result<Option<SingleRomZipEntry>, String>
where
    F: Fn(&str) -> bool,
{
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
        let Some(single_ext) = entry.ext_lower() else {
            continue;
        };
        if single_ext == ".zip" {
            return Err("zip contains nested .zip archive".into());
        }
        let matched_ext = entry
            .two_dot_ext_lower()
            .filter(|e| is_active_ext(e))
            .or_else(|| is_active_ext(&single_ext).then_some(single_ext));
        if let Some(ext) = matched_ext {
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
            matched = Some(SingleRomZipEntry {
                entry: entry.clone(),
                ext_lower: ext,
            });
        }
    }
    Ok(matched)
}

/// Inspects a `.zip` file's central directory for transparent single-ROM scanning.
pub fn find_single_rom_in_zip<F>(file: &mut File, is_active_ext: F) -> Result<Option<SingleRomZipEntry>, String>
where
    F: Fn(&str) -> bool,
{
    let entries = read_central_directory(file)?;
    find_single_rom_in_entries(&entries, is_active_ext)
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
    let never = AtomicBool::new(false);
    sha256_zip_entry_with_cancel(file, entry, &never)
}

/// Like [`sha256_zip_entry`], aborting promptly when `cancel` becomes `true`.
pub fn sha256_zip_entry_with_cancel(
    file: &mut File,
    entry: &ZipEntryInfo,
    cancel: &AtomicBool,
) -> Result<String, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("scan cancelled".into());
    }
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
    let mut crc = flate2::Crc::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("scan cancelled".into());
        }
        let n = reader.read(&mut buf).map_err(|e| format!("zip inflate error: {e}"))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > MAX_ZIP_ROM_BYTES || total > entry.uncompressed {
            return Err("zip bomb detected: decompressed bytes exceed declared/64 MiB limit".into());
        }
        crc.update(&buf[..n]);
        hasher.update(&buf[..n]);
    }
    if total != entry.uncompressed {
        return Err("zip entry decompressed size mismatch".into());
    }
    if crc.sum() != entry.crc32 {
        return Err(format!(
            "zip entry CRC32 mismatch (expected {:08x}, got {:08x})",
            entry.crc32,
            crc.sum()
        ));
    }
    Ok(apps::hex(&hasher.finalize()))
}

#[cfg(unix)]
fn is_single_component(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/') && !name.contains('\0')
}

#[cfg(unix)]
fn verify_dir_fd(fd: libc::c_int, label: &str) -> Result<(), String> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err(format!("fstat {label}: {}", io::Error::last_os_error()));
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        return Err(format!("refusing non-directory {label}"));
    }
    if gizlet_base::users::is_root() && st.st_uid != 0 {
        return Err(format!("refusing non-root directory {label} (uid {})", st.st_uid));
    }
    Ok(())
}

/// Opens (and creates when `create == true`) a chain of subdirectories below `base` using
/// `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` + `mkdirat` + `openat`, verifying every
/// component is a real directory (and root-owned when running as root).
///
/// Returns `Ok(None)` when `create == false` and any component does not exist.
#[cfg(unix)]
pub fn open_verified_dir_chain(
    base: &Path,
    subdirs: &[(&str, u32)],
    create: bool,
) -> Result<Option<std::os::fd::OwnedFd>, String> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    if create {
        match fs::symlink_metadata(base) {
            Ok(m) => {
                if m.file_type().is_symlink() {
                    return Err(format!("refusing symlink directory {}", base.display()));
                }
                if !m.file_type().is_dir() {
                    return Err(format!("{} is not a directory", base.display()));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                gizlet_base::users::create_traversable_parents(base)
                    .map_err(|e| format!("{}: {e}", base.display()))?;
                match fs::create_dir(base) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(format!("{}: {e}", base.display())),
                }
                gizlet_base::users::set_mode(base, 0o755)
                    .map_err(|e| format!("{}: {e}", base.display()))?;
            }
            Err(e) => return Err(format!("{}: {e}", base.display())),
        }
    }

    let base_c = CString::new(base.as_os_str().as_bytes())
        .map_err(|_| format!("invalid directory path {}", base.display()))?;
    let base_fd = unsafe {
        libc::open(
            base_c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if base_fd < 0 {
        let err = io::Error::last_os_error();
        if !create && err.raw_os_error() == Some(libc::ENOENT) {
            return Ok(None);
        }
        return Err(format!("{}: {err}", base.display()));
    }
    let mut cur = unsafe { OwnedFd::from_raw_fd(base_fd) };
    verify_dir_fd(cur.as_raw_fd(), &base.display().to_string())?;

    let mut display_path = base.to_path_buf();
    for (name, mode) in subdirs {
        if !is_single_component(name) {
            return Err(format!("invalid directory component {name:?}"));
        }
        display_path.push(name);
        let name_c = CString::new(*name).map_err(|_| format!("invalid directory component {name:?}"))?;
        if create && unsafe { libc::mkdirat(cur.as_raw_fd(), name_c.as_ptr(), (*mode) as libc::mode_t) } != 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EEXIST) {
                return Err(format!("{}: {err}", display_path.display()));
            }
        }
        let child_fd = unsafe {
            libc::openat(
                cur.as_raw_fd(),
                name_c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if child_fd < 0 {
            let err = io::Error::last_os_error();
            if !create && err.raw_os_error() == Some(libc::ENOENT) {
                return Ok(None);
            }
            return Err(format!("{}: {err}", display_path.display()));
        }
        let child = unsafe { OwnedFd::from_raw_fd(child_fd) };
        verify_dir_fd(child.as_raw_fd(), &display_path.display().to_string())?;
        if create && unsafe { libc::fchmod(child.as_raw_fd(), (*mode) as libc::mode_t) } != 0 {
            return Err(format!(
                "chmod {}: {}",
                display_path.display(),
                io::Error::last_os_error()
            ));
        }
        cur = child;
    }

    Ok(Some(cur))
}

/// Checks whether `file_name` inside verified `dir_fd` already exists as a safe, non-empty
/// regular file (and root-owned, non-group/world-writable when running as root).
/// Rejects symlinks, directories, or unsafe entries instead of following them.
#[cfg(unix)]
pub fn stat_cached_file_in_dir(dir_fd: libc::c_int, file_name: &str) -> Result<Option<u64>, String> {
    use std::ffi::CString;

    if !is_single_component(file_name) {
        return Err(format!("invalid cache filename {file_name:?}"));
    }
    let name_c = CString::new(file_name).map_err(|_| format!("invalid cache filename {file_name:?}"))?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(dir_fd, name_c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ENOENT) {
            return Ok(None);
        }
        return Err(format!("fstatat {file_name}: {err}"));
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(format!("refusing non-regular ROM cache entry {file_name:?}"));
    }
    if gizlet_base::users::is_root() && (st.st_uid != 0 || (st.st_mode & 0o022) != 0) {
        return Err(format!("refusing unsafe ROM cache entry {file_name:?}"));
    }
    if st.st_size <= 0 {
        return Ok(None);
    }
    Ok(Some(st.st_size as u64))
}

/// Prunes files inside verified `dir_fd` whose filename starts with `prefix` (except `keep`),
/// using `fdopendir` + `unlinkat` so symlinks are never followed and only regular entries are removed.
#[cfg(unix)]
pub fn prune_dir_fd_by_prefix(dir_fd: libc::c_int, prefix: &str, keep: Option<&str>) {
    use std::ffi::{CStr, CString};

    let dup_fd = unsafe { libc::fcntl(dir_fd, libc::F_DUPFD_CLOEXEC, 0) };
    if dup_fd < 0 {
        return;
    }
    let dp = unsafe { libc::fdopendir(dup_fd) };
    if dp.is_null() {
        unsafe { libc::close(dup_fd) };
        return;
    }
    let mut to_unlink: Vec<CString> = Vec::new();
    loop {
        let ent = unsafe { libc::readdir(dp) };
        if ent.is_null() {
            break;
        }
        let raw = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
        let name = raw.to_string_lossy();
        if name.starts_with(prefix) && keep != Some(name.as_ref()) {
            if let Ok(c) = CString::new(raw.to_bytes()) {
                to_unlink.push(c);
            }
        }
    }
    unsafe { libc::closedir(dp) };
    for name_c in to_unlink {
        unsafe {
            libc::unlinkat(dir_fd, name_c.as_ptr(), 0);
        }
    }
}

/// Stream-extracts `entry` from `zip_path` into verified directory descriptor `dir_fd` under
/// `final_name` using `openat(..., O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o644)`,
/// `fchown`/`fchmod`, and `renameat`, enforcing the 64 MiB decompressed cap and never following
/// symlinks or removing an existing temporary filename before creation.
#[cfg(unix)]
pub fn extract_zip_entry_into_dir_fd(
    zip_path: &Path,
    entry: &ZipEntryInfo,
    dir_fd: libc::c_int,
    final_name: &str,
) -> Result<u64, String> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};

    if !is_single_component(final_name) {
        return Err(format!("invalid destination filename {final_name:?}"));
    }
    if entry.encrypted || entry.is_symlink || entry.is_dir {
        return Err("forbidden zip entry type".into());
    }
    if entry.uncompressed == 0 || entry.uncompressed > MAX_ZIP_ROM_BYTES {
        return Err(format!(
            "zip entry size {} exceeds 64 MiB limit",
            entry.uncompressed
        ));
    }
    verify_dir_fd(dir_fd, "ROM cache directory")?;

    let final_c = CString::new(final_name).map_err(|_| format!("invalid filename {final_name:?}"))?;
    let mut existing: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(dir_fd, final_c.as_ptr(), &mut existing, libc::AT_SYMLINK_NOFOLLOW) } == 0
        && (existing.st_mode & libc::S_IFMT) != libc::S_IFREG
    {
        return Err(format!("refusing non-regular destination {final_name:?}"));
    }

    let mut file = open_nofollow(zip_path).map_err(|e| format!("{}: {e}", zip_path.display()))?;
    seek_to_entry_data(&mut file, entry)?;

    // Exclusively create a brand-new temporary file inside `dir_fd` (never unlink-then-create).
    let pid = std::process::id();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut opened: Option<(CString, File)> = None;
    for attempt in 0u32..64 {
        let tmp_name = format!(".rom-tmp-{pid}-{seq}-{attempt}");
        let tmp_c = CString::new(tmp_name.as_str()).map_err(|_| "invalid temp filename".to_string())?;
        let fd = unsafe {
            libc::openat(
                dir_fd,
                tmp_c.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o644 as libc::c_uint,
            )
        };
        if fd >= 0 {
            opened = Some((tmp_c, unsafe { File::from_raw_fd(fd) }));
            break;
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EEXIST) {
            continue;
        }
        return Err(format!("openat temp file {tmp_name}: {err}"));
    }
    let (tmp_c, mut out) =
        opened.ok_or_else(|| "could not create exclusive temporary ROM cache file".to_string())?;

    let extract_res = (|| -> Result<u64, String> {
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
        let mut crc = flate2::Crc::new();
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
            crc.update(&buf[..n]);
            out.write_all(&buf[..n])
                .map_err(|e| format!("write ROM cache {final_name}: {e}"))?;
        }
        if total != entry.uncompressed {
            return Err("zip entry decompressed size mismatch".into());
        }
        if crc.sum() != entry.crc32 {
            return Err(format!(
                "zip entry CRC32 mismatch (expected {:08x}, got {:08x})",
                entry.crc32,
                crc.sum()
            ));
        }
        out.sync_all()
            .map_err(|e| format!("fsync ROM cache {final_name}: {e}"))?;
        let raw_fd = out.as_raw_fd();
        if gizlet_base::users::is_root() && unsafe { libc::fchown(raw_fd, 0, 0) } != 0 {
            return Err(format!("fchown ROM cache {final_name}: {}", io::Error::last_os_error()));
        }
        if unsafe { libc::fchmod(raw_fd, 0o644 as libc::mode_t) } != 0 {
            return Err(format!("fchmod ROM cache {final_name}: {}", io::Error::last_os_error()));
        }
        drop(out);
        if unsafe { libc::renameat(dir_fd, tmp_c.as_ptr(), dir_fd, final_c.as_ptr()) } != 0 {
            return Err(format!(
                "renameat ROM cache {final_name}: {}",
                io::Error::last_os_error()
            ));
        }
        let _ = unsafe { libc::fsync(dir_fd) };
        Ok(total)
    })();

    if extract_res.is_err() {
        unsafe {
            libc::unlinkat(dir_fd, tmp_c.as_ptr(), 0);
        }
    }
    extract_res
}

/// Stream-extracts `entry` from `zip_path` to `dest_path` atomically, enforcing the 64 MiB
/// decompressed byte cap, `O_NOFOLLOW` source open, verified no-follow parent directory
/// descriptor, exclusive temporary file creation, and `0644` permissions (`root` when root).
pub fn extract_zip_entry_to_file(
    zip_path: &Path,
    entry: &ZipEntryInfo,
    dest_path: &Path,
) -> Result<u64, String> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let parent = dest_path
            .parent()
            .ok_or_else(|| format!("invalid destination path {}", dest_path.display()))?;
        let final_name = dest_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("invalid destination filename {}", dest_path.display()))?;
        let dir_fd = open_verified_dir_chain(parent, &[], true)?
            .ok_or_else(|| format!("missing destination directory {}", parent.display()))?;
        extract_zip_entry_into_dir_fd(zip_path, entry, dir_fd.as_raw_fd(), final_name)
    }
    #[cfg(not(unix))]
    {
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
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = dest_path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
        let extract_res = (|| -> Result<u64, String> {
            let mut out = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .map_err(|e| format!("{}: {e}", tmp.display()))?;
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
            let mut crc = flate2::Crc::new();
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
                crc.update(&buf[..n]);
                out.write_all(&buf[..n]).map_err(|e| format!("{}: {e}", tmp.display()))?;
            }
            if total != entry.uncompressed {
                return Err("zip entry decompressed size mismatch".into());
            }
            if crc.sum() != entry.crc32 {
                return Err(format!(
                    "zip entry CRC32 mismatch (expected {:08x}, got {:08x})",
                    entry.crc32,
                    crc.sum()
                ));
            }
            out.sync_all().map_err(|e| format!("{}: {e}", tmp.display()))?;
            drop(out);
            fs::rename(&tmp, dest_path).map_err(|e| format!("{}: {e}", dest_path.display()))?;
            let _ = gizlet_base::sync_parent_dir(dest_path);
            Ok(total)
        })();
        if extract_res.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        extract_res
    }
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
        let mut buf = vec![0u8; 64 * 1024];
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
            let mut crc = flate2::Crc::new();
            let mut copied = 0u64;
            loop {
                let n = reader.read(&mut buf).map_err(|e| format!("{rel}: {e}"))?;
                if n == 0 {
                    break;
                }
                copied += n as u64;
                if copied > entry.uncompressed {
                    return Err(format!("{rel}: decompressed size exceeds declared header"));
                }
                crc.update(&buf[..n]);
                out.write_all(&buf[..n]).map_err(|e| format!("{}: {e}", target.display()))?;
            }
            if copied != entry.uncompressed {
                return Err(format!("{rel}: decompressed size mismatch"));
            }
            if crc.sum() != entry.crc32 {
                return Err(format!(
                    "{rel}: CRC32 mismatch (expected {:08x}, got {:08x})",
                    entry.crc32,
                    crc.sum()
                ));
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
        let _ = gizlet_base::sync_dir(parent);
        Ok((files_count, written_total))
    })();

    if res.is_err() {
        let _ = fs::remove_dir_all(&stage);
    }
    res
}

fn set_mode_best_effort(path: &Path, mode: u32) -> Result<(), String> {
    match gizlet_base::users::set_mode(path, mode) {
        Ok(()) => Ok(()),
        // exFAT mounted with dmask/fmask refuses chmod with EPERM / EOPNOTSUPP / EINVAL.
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput
            ) =>
        {
            Ok(())
        }
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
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
        if gizlet_base::users::is_root() {
            let _ = std::os::unix::fs::lchown(path, Some(0), Some(0));
        }
        if meta.file_type().is_dir() {
            set_mode_best_effort(path, 0o755)?;
            for entry in fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))? {
                let entry = entry.map_err(|e| format!("{}: {e}", path.display()))?;
                walk(&entry.path())?;
            }
        } else if meta.file_type().is_file() {
            set_mode_best_effort(path, 0o644)?;
        }
        Ok(())
    }
    walk(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestZipEntry<'a> = (&'a [u8], &'a [u8], u16, &'a [u8]);

    fn build_test_zip(entries: &[TestZipEntry<'_>]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for &(name, data, flags, extra) in entries {
            let offset = out.len() as u32;
            let mut crc = flate2::Crc::new();
            crc.update(data);
            let crc32 = crc.sum();
            let size = data.len() as u32;

            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&flags.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&crc32.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&(extra.len() as u16).to_le_bytes());
            out.extend_from_slice(name);
            out.extend_from_slice(extra);
            out.extend_from_slice(data);

            cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            cd.extend_from_slice(&0x0314u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&flags.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&crc32.to_le_bytes());
            cd.extend_from_slice(&size.to_le_bytes());
            cd.extend_from_slice(&size.to_le_bytes());
            cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&(extra.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&((0o100644u32) << 16).to_le_bytes());
            cd.extend_from_slice(&offset.to_le_bytes());
            cd.extend_from_slice(name);
            cd.extend_from_slice(extra);
        }
        let cd_offset = out.len() as u32;
        let cd_size = cd.len() as u32;
        let count = entries.len() as u16;
        out.extend_from_slice(&cd);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn unicode_path_extra(raw_name: &[u8], utf8_name: &str) -> Vec<u8> {
        let mut crc = flate2::Crc::new();
        crc.update(raw_name);
        let mut data = Vec::with_capacity(5 + utf8_name.len());
        data.push(1u8);
        data.extend_from_slice(&crc.sum().to_le_bytes());
        data.extend_from_slice(utf8_name.as_bytes());
        let mut extra = Vec::with_capacity(4 + data.len());
        extra.extend_from_slice(&0x7075u16.to_le_bytes());
        extra.extend_from_slice(&(data.len() as u16).to_le_bytes());
        extra.extend_from_slice(&data);
        extra
    }

    #[test]
    fn decode_zip_entry_name_handles_utf8_extra_gbk_sjis_and_lossy_fallback() {
        // 1. UTF-8 flag (bit 11) and raw UTF-8 without bit 11.
        assert_eq!(decode_zip_entry_name("魂斗罗.nes".as_bytes(), 0x0800, &[]), "魂斗罗.nes");
        assert_eq!(decode_zip_entry_name("中文UTF8无标志.gba".as_bytes(), 0, &[]), "中文UTF8无标志.gba");
        assert_eq!(decode_zip_entry_name(b"hack013.gba", 0, &[]), "hack013.gba");

        // 2. Info-ZIP 0x7075 Unicode Path extra field overrides legacy bytes when CRC matches.
        let legacy_raw = b"fallback.gba";
        let extra = unicode_path_extra(legacy_raw, "火焰纹章.gba");
        assert_eq!(decode_zip_entry_name(legacy_raw, 0, &extra), "火焰纹章.gba");
        let bad_crc_extra = unicode_path_extra(b"other.gba", "火焰纹章.gba");
        assert_eq!(decode_zip_entry_name(legacy_raw, 0, &bad_crc_extra), "fallback.gba");

        // 3. Simplified & Traditional Chinese GBK/GB18030 without UTF-8 flag.
        for sample in [
            "1.古巴战士无闪烁不死H.nes",
            "1942[无敌版].gbc",
            "[汉化]口袋妖怪绿宝石.gba",
            "恶魔城晓月圆舞曲.gba",
            "星之卡比 梦之泉の物语.nes",
            "聖劍傳說3.sfc",
            "惡魔城-曉月圓舞曲.gba",
        ] {
            let (raw, _, had_err) = encoding_rs::GB18030.encode(sample);
            assert!(!had_err, "encode GB18030 failed for {sample}");
            assert_eq!(decode_zip_entry_name(&raw, 0, &[]), sample, "GBK decode mismatch for {sample}");
        }

        // 4. Japanese Shift-JIS (kana, pure kanji, halfwidth katakana, and 0x5C trail bytes).
        for sample in [
            "ポケットモンスター エメラルド.gba",
            "ゼルダの伝説 夢をみる島.gb",
            "スーパーマリオ ソ.nes",
            "能力開発.gba",
            "三国志IV.sfc",
            "真・女神転生.sfc",
            "ロックマン(ｼﾞｬﾊﾟﾝ).sfc",
        ] {
            let (raw, _, had_err) = encoding_rs::SHIFT_JIS.encode(sample);
            assert!(!had_err, "encode SHIFT_JIS failed for {sample}");
            assert_eq!(decode_zip_entry_name(&raw, 0, &[]), sample, "Shift-JIS decode mismatch for {sample}");
        }

        // 5. Undecodable bytes fall back cleanly to lossy UTF-8.
        let lossy = decode_zip_entry_name(b"\xff\xfe.nes", 0, &[]);
        assert!(lossy.ends_with(".nes"));
        assert!(lossy.contains('\u{FFFD}'));
    }

    #[test]
    fn read_central_directory_preserves_b64_and_avoids_0x5c_trail_byte_split() {
        let base = std::env::temp_dir().join(format!(
            "gizlet-zip-inspect-cjk-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let (sjis_raw, _, _) = encoding_rs::SHIFT_JIS.encode("スーパーマリオ ソ.nes");
        assert!(sjis_raw.contains(&b'\\'), "Shift-JIS ソ must contain 0x5C trail byte");
        let (gbk_raw, _, _) = encoding_rs::GB18030.encode("1942[无敌版].gbc");
        let extra_raw = b"slot.gba";
        let extra_7075 = unicode_path_extra(extra_raw, "黄金太阳.gba");

        let zip_bytes = build_test_zip(&[
            (&sjis_raw, b"NES\x1aDATA", 0, &[]),
            (&gbk_raw, b"GBCDATA", 0, &[]),
            (b"plain.gba", b"GBADATA", 0x0800, &[]),
            (extra_raw, b"GBA7075", 0, &extra_7075),
        ]);
        let zip_path = base.join("sample.zip");
        fs::write(&zip_path, &zip_bytes).unwrap();

        let mut file = File::open(&zip_path).unwrap();
        let entries = read_central_directory(&mut file).unwrap();
        assert_eq!(entries.len(), 4);

        assert_eq!(entries[0].display_name, "スーパーマリオ ソ.nes");
        assert!(!entries[0].is_dir);
        assert_eq!(entries[0].ext_lower().as_deref(), Some(".nes"));
        assert_eq!(
            entries[0].raw_name_b64().as_deref(),
            Some(base64::engine::general_purpose::STANDARD.encode(sjis_raw.as_ref()).as_str())
        );

        assert_eq!(entries[1].display_name, "1942[无敌版].gbc");
        assert_eq!(entries[1].ext_lower().as_deref(), Some(".gbc"));
        assert!(entries[1].raw_name_b64().is_some());

        assert_eq!(entries[2].display_name, "plain.gba");
        assert_eq!(entries[2].raw_name_b64(), None);

        assert_eq!(entries[3].display_name, "黄金太阳.gba");
        assert_eq!(
            entries[3].raw_name_b64().as_deref(),
            Some(base64::engine::general_purpose::STANDARD.encode(extra_raw).as_str())
        );

        let _ = fs::remove_dir_all(&base);
    }
}
