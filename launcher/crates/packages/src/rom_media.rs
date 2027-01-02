//! OS adapter around `gizlet_rom::media` (mirroring `rom_saves.rs`):
//! - Zero-extra-walk media index construction from `VolumeFileIndex`
//! - `O_NOFOLLOW` volume-contained local cover reads with `image_size` (≤ 4096², ≤ 16 MiB) bomb guard
//! - `O_NOFOLLOW` volume-contained local preview video container magic verification (`ftyp` / EBML, ≤ 64 MiB)

use crate::local_assets::file_index::VolumeFileIndex;
pub use gizlet_rom::media::{
    is_supported_cover_path, is_supported_video_path, normalize_rel_path, MediaDirCache,
    ResolvedLocalMedia, VolumeMediaIndex, IMAGE_EXTENSIONS, VIDEO_EXTENSIONS,
};
use gizlet_rom::saves::open_file_contained_nofollow;
use std::collections::BTreeMap;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::UNIX_EPOCH;

/// Maximum local boxart image size (16 MiB).
pub const MAX_ROM_COVER_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum local boxart image dimensions (`4096 × 4096`, 16 MP).
pub const MAX_ROM_COVER_DIM: u32 = 4096;
pub const MAX_ROM_COVER_PIXELS: u64 = (MAX_ROM_COVER_DIM as u64) * (MAX_ROM_COVER_DIM as u64);
/// Maximum local preview video file size (64 MiB).
pub const MAX_ROM_VIDEO_BYTES: u64 = 64 * 1024 * 1024;

/// Validated, volume-contained local boxart image ready for raylib memory decoding.
#[derive(Clone, Debug)]
pub struct ValidatedLocalCover {
    /// Canonical lowercase extension derived from verified magic bytes (`.png`, `.jpg`, `.bmp`).
    pub ext: String,
    /// `(mtime_secs, mtime_nanos, byte_len)` for `art-v1` RGBA8 cache validation.
    pub stamp: (u64, u32, u64),
    pub bytes: Vec<u8>,
}

/// Verified container format for a local ROM preview video.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalVideoContainer {
    Mp4,
    Matroska,
}

fn detect_cover_magic_ext(head: &[u8]) -> Option<&'static str> {
    if head.len() >= 8 && head[..8] == [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a] {
        Some(".png")
    } else if head.len() >= 3 && head[..3] == [0xff, 0xd8, 0xff] {
        Some(".jpg")
    } else if head.len() >= 2 && head[..2] == *b"BM" {
        Some(".bmp")
    } else {
        None
    }
}

/// Opens, validates, and reads a local boxart cover strictly beneath `vol_root` with
/// `O_NOFOLLOW` on every path component, header magic verification, and `≤ 4096×4096 / 16 MiB` limits.
pub fn open_validated_cover(vol_root: &Path, target: &Path) -> Result<ValidatedLocalCover, String> {
    let mut file = open_file_contained_nofollow(vol_root, target)?;
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot fstat {}: {e}", target.display()))?;
    if !meta.is_file() {
        return Err(format!("not a regular file: {}", target.display()));
    }
    let len = meta.len();
    if len == 0 || len > MAX_ROM_COVER_BYTES {
        return Err(format!(
            "cover file size out of bounds ({len} bytes): {}",
            target.display()
        ));
    }
    let dur = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .unwrap_or_default();
    let stamp = (dur.as_secs(), dur.subsec_nanos(), len);

    let dims = gizlet_base::image_size::dimensions(BufReader::new(&mut file))
        .ok_or_else(|| format!("unrecognized or corrupt cover header: {}", target.display()))?;
    if dims.0 == 0
        || dims.1 == 0
        || dims.0 > MAX_ROM_COVER_DIM
        || dims.1 > MAX_ROM_COVER_DIM
        || !gizlet_base::image_size::fits(Some(dims), MAX_ROM_COVER_PIXELS)
    {
        return Err(format!(
            "cover dimensions {}x{} exceed {}x{} limit: {}",
            dims.0,
            dims.1,
            MAX_ROM_COVER_DIM,
            MAX_ROM_COVER_DIM,
            target.display()
        ));
    }

    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("cannot rewind {}: {e}", target.display()))?;
    let mut bytes = Vec::with_capacity(len.min(MAX_ROM_COVER_BYTES) as usize);
    file.take(MAX_ROM_COVER_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read {}: {e}", target.display()))?;
    if bytes.is_empty() || (bytes.len() as u64) > MAX_ROM_COVER_BYTES {
        return Err(format!(
            "cover file size changed beyond limit: {}",
            target.display()
        ));
    }
    let ext = detect_cover_magic_ext(&bytes)
        .ok_or_else(|| format!("unsupported cover format (expected PNG/JPEG/BMP): {}", target.display()))?;

    Ok(ValidatedLocalCover {
        ext: ext.to_string(),
        stamp,
        bytes,
    })
}

/// Validates a local ROM preview video strictly beneath `vol_root` with `O_NOFOLLOW`,
/// checking `S_IFREG`, `≤ 64 MiB` cap, and ISO BMFF (`ftyp`) or EBML (`0x1A45DFA3`) magic bytes.
pub fn validate_local_video(vol_root: &Path, target: &Path) -> Result<LocalVideoContainer, String> {
    let mut file = open_file_contained_nofollow(vol_root, target)?;
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot fstat {}: {e}", target.display()))?;
    if !meta.is_file() {
        return Err(format!("not a regular file: {}", target.display()));
    }
    let len = meta.len();
    if !(12..=MAX_ROM_VIDEO_BYTES).contains(&len) {
        return Err(format!(
            "video file size out of bounds ({len} bytes): {}",
            target.display()
        ));
    }
    let mut head = [0u8; 16];
    let mut filled = 0;
    while filled < 12 {
        match file.read(&mut head[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("cannot read video header {}: {e}", target.display())),
        }
    }
    if filled >= 8 && &head[4..8] == b"ftyp" {
        Ok(LocalVideoContainer::Mp4)
    } else if filled >= 4 && head[..4] == [0x1a, 0x45, 0xdf, 0xa3] {
        Ok(LocalVideoContainer::Matroska)
    } else {
        Err(format!(
            "unsupported preview video container magic: {}",
            target.display()
        ))
    }
}

/// Resolves local covers and preview videos for every ROM in `rom_targets` (`(display_path, zip_entry, platform)`)
/// using the already-indexed [`VolumeFileIndex`] with ZERO extra SD card directory walks.
///
/// Returned map is keyed by canonical lowercase relative ROM path (`display_path`).
pub fn resolve_volume_media_map(
    vol_root: &Path,
    file_idx: &VolumeFileIndex,
    rom_targets: &[(&str, Option<&str>, Option<&str>)],
) -> BTreeMap<String, ResolvedLocalMedia> {
    if rom_targets.is_empty() || file_idx.files.is_empty() {
        return BTreeMap::new();
    }
    let rel_paths: Vec<&str> = file_idx.files.iter().map(|f| f.p.as_str()).collect();
    let media_idx = VolumeMediaIndex::from_rel_paths(vol_root, &rel_paths);
    let reg = gizlet_base::platforms::current();
    let mut out = BTreeMap::new();
    for &(rel_path, zip_entry, platform) in rom_targets {
        let Some(norm) = normalize_rel_path(rel_path) else {
            continue;
        };
        let key = norm.to_ascii_lowercase();
        if out.contains_key(&key) {
            continue;
        }
        let resolved = media_idx.resolve_rom(&norm, zip_entry, platform, &reg);
        if resolved.has_media() {
            out.insert(key, resolved);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "gizlet-rom-media-os-{name}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn minimal_png(w: u32, h: u32) -> Vec<u8> {
        let mut png = vec![
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
        ];
        png.extend_from_slice(&w.to_be_bytes());
        png.extend_from_slice(&h.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        png
    }

    #[test]
    fn validates_good_cover_and_rejects_oversized_or_non_image_or_bad_video() {
        let vol = temp_dir("validate");
        fs::create_dir_all(vol.join("media")).unwrap();

        let good_png = vol.join("media/box.png");
        fs::write(&good_png, minimal_png(320, 440)).unwrap();
        let cov = open_validated_cover(&vol, &good_png).unwrap();
        assert_eq!(cov.ext, ".png");

        // Oversized dimensions (5000x5000) must be blocked before pixel decode.
        let bomb_png = vol.join("media/bomb.png");
        fs::write(&bomb_png, minimal_png(5000, 5000)).unwrap();
        assert!(open_validated_cover(&vol, &bomb_png).is_err());

        // MP4 ftyp & MKV/WebM EBML magic accepted; random bytes rejected.
        let mp4 = vol.join("media/clip.mp4");
        fs::write(&mp4, b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00").unwrap();
        assert_eq!(validate_local_video(&vol, &mp4).unwrap(), LocalVideoContainer::Mp4);

        let webm = vol.join("media/clip.webm");
        fs::write(&webm, b"\x1a\x45\xdf\xa3\x9f\x42\x86\x81\x01\x42\xf7\x81").unwrap();
        assert_eq!(validate_local_video(&vol, &webm).unwrap(), LocalVideoContainer::Matroska);

        let bogus = vol.join("media/bogus.mp4");
        fs::write(&bogus, b"NOT_A_VIDEO_FILE_AT_ALL").unwrap();
        assert!(validate_local_video(&vol, &bogus).is_err());

        let _ = fs::remove_dir_all(&vol);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_cover_and_video_escaping_volume() {
        use std::os::unix::fs::symlink;
        let vol = temp_dir("sym-vol");
        let outside = temp_dir("sym-out");
        let out_png = outside.join("secret.png");
        fs::write(&out_png, minimal_png(128, 128)).unwrap();
        let out_mp4 = outside.join("secret.mp4");
        fs::write(&out_mp4, b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00").unwrap();

        let link_png = vol.join("cover.png");
        let link_mp4 = vol.join("video.mp4");
        symlink(&out_png, &link_png).unwrap();
        symlink(&out_mp4, &link_mp4).unwrap();

        assert!(open_validated_cover(&vol, &link_png).is_err());
        assert!(validate_local_video(&vol, &link_mp4).is_err());

        let _ = fs::remove_dir_all(&vol);
        let _ = fs::remove_dir_all(&outside);
    }
}
