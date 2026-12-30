//! User-customizable launcher background music (BGM) and UI sound effects (SFX)
//! loaded from `GIZLETDATA/shared/launcher/` (with built-in fallbacks).
//!
//! Layout inside `GIZLETDATA/shared/launcher/` (`/media/tf1/shared/launcher/`):
//! - `README.md` — created and kept up to date automatically by Gizlet OS
//!   (other files in the directory are never modified or removed).
//! - `bgm.{mp3,ogg,wav}` — optional single looping BGM track (priority: mp3 > ogg > wav).
//! - `bgm/*.{mp3,ogg,wav}` — optional alphabetical BGM playlist (used when no root `bgm.*`
//!   file is present, up to [`MAX_PLAYLIST_TRACKS`] tracks).
//! - `sfx/<cue>.{wav,ogg,mp3}` (or `<cue>.{wav,ogg,mp3}` directly in `shared/launcher/`) —
//!   optional per-cue UI sound overrides matching [`Sfx::name`] (priority: wav > ogg > mp3).

use gizlet_packages::storage_v2::{detect_tf1, Tf1Volume};
use rayui::platform::sound::{MusicTrack, Player, Sfx, MAX_BGM_FILE_BYTES, MAX_SFX_OVERRIDE_BYTES};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

/// Subdirectory inside `GIZLETDATA/shared/` (and `<prefix>/device/shared/`) for launcher assets.
pub const LAUNCHER_SHARED_SUBDIR: &str = "launcher";
/// Managed instruction file inside `shared/launcher/`.
pub const LAUNCHER_README_NAME: &str = "README.md";
/// Optional environment override for the custom audio directory (used in desktop dev/tests).
pub const ENV_LAUNCHER_AUDIO_DIR: &str = "GIZLET_LAUNCHER_AUDIO_DIR";
/// Maximum number of playlist tracks loaded from `shared/launcher/bgm/`.
pub const MAX_PLAYLIST_TRACKS: usize = 64;

/// Canonical `shared/launcher/README.md` written on flash/boot/OTA.
pub const LAUNCHER_AUDIO_README: &str = include_str!("../assets/launcher-readme.md");

const BGM_EXTS: [&str; 3] = ["mp3", "ogg", "wav"];
const SFX_EXTS: [&str; 3] = ["wav", "ogg", "mp3"];

/// Discovered custom launcher audio overrides ready to attach to a [`Player`].
#[derive(Clone, Debug, Default)]
pub struct CustomAudio {
    bgm_tracks: Vec<MusicTrack>,
    sfx_overrides: Vec<(Sfx, &'static str, Vec<u8>)>,
}

impl CustomAudio {
    /// Discovers custom BGM tracks and SFX overrides from the active launcher audio directory.
    pub fn discover_for_prefix(prefix: &Path) -> Self {
        let dir = resolve_audio_dir(prefix);
        Self::discover_in(&dir)
    }

    /// Discovers custom BGM tracks and SFX overrides inside `dir`.
    pub fn discover_in(dir: &Path) -> Self {
        if !dir.is_dir() {
            return Self::default();
        }
        let root_files = scan_regular_files(dir);
        let bgm_tracks = discover_bgm(dir, &root_files);
        let sfx_dir = dir.join("sfx");
        let sfx_files = if sfx_dir.is_dir() { scan_regular_files(&sfx_dir) } else { HashMap::new() };
        let sfx_overrides = discover_sfx(&sfx_files, &root_files);
        Self { bgm_tracks, sfx_overrides }
    }

    /// Applies all discovered custom SFX overrides to `player`.
    pub fn apply_sfx(&self, player: &mut Player) {
        for (sfx, ext, bytes) in &self.sfx_overrides {
            player.set_sfx_override(*sfx, ext, bytes.clone());
        }
    }

    /// Returns the discovered custom BGM playlist (empty when using the built-in BGM).
    pub fn bgm_tracks(&self) -> Vec<MusicTrack> {
        self.bgm_tracks.clone()
    }

    /// Returns the number of discovered custom SFX overrides.
    #[cfg(test)]
    pub fn sfx_count(&self) -> usize {
        self.sfx_overrides.len()
    }
}

/// Resolves the read directory for custom launcher audio.
///
/// Order:
/// 1. `GIZLET_LAUNCHER_AUDIO_DIR` env override when set and non-empty.
/// 2. `<tf1_public>/shared/launcher` (`/media/tf1/shared/launcher`) on 4-partition storage-v2 cards.
/// 3. `<prefix>/device/shared/launcher` on legacy 3-partition cards or isolated desktop prefixes.
pub fn resolve_audio_dir(prefix: &Path) -> PathBuf {
    if let Some(env_dir) = std::env::var_os(ENV_LAUNCHER_AUDIO_DIR).filter(|v| !v.is_empty()) {
        return PathBuf::from(env_dir);
    }
    if let Some(tf1) = detect_tf1(prefix) {
        return tf1.shared_public_dir().join(LAUNCHER_SHARED_SUBDIR);
    }
    prefix.join("device/shared").join(LAUNCHER_SHARED_SUBDIR)
}

/// Ensures `GIZLETDATA/shared/launcher/` exists and creates or force-updates
/// `shared/launcher/README.md` when missing or outdated. Never modifies or removes
/// any other file in the directory.
pub fn sync_launcher_readme_for_prefix(prefix: &Path) -> io::Result<bool> {
    let Some(tf1) = detect_tf1(prefix) else {
        return Ok(false);
    };
    sync_launcher_readme_on_tf1(&tf1)
}

/// Ensures `<tf1_rw>/shared/launcher/README.md` matches [`LAUNCHER_AUDIO_README`],
/// leaving every other file in `shared/launcher/` untouched.
pub fn sync_launcher_readme_on_tf1(tf1: &Tf1Volume) -> io::Result<bool> {
    let dir = tf1.shared_rw_dir().join(LAUNCHER_SHARED_SUBDIR);
    sync_launcher_readme_in(&dir)
}

/// Creates `dir` and writes/updates `dir/README.md` if missing or different from
/// [`LAUNCHER_AUDIO_README`], leaving all other files in `dir` untouched.
/// Returns `Ok(true)` when `README.md` was written, `Ok(false)` when already up to date.
pub fn sync_launcher_readme_in(dir: &Path) -> io::Result<bool> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fs::create_dir_all(dir)?;
    let target = dir.join(LAUNCHER_README_NAME);
    if fs::symlink_metadata(&target).is_ok_and(|m| m.is_dir()) {
        return Err(io::Error::new(
            io::ErrorKind::IsADirectory,
            format!("{} is a directory", target.display()),
        ));
    }
    let expected = LAUNCHER_AUDIO_README.as_bytes();
    if fs::read(&target).ok().as_deref() == Some(expected) {
        return Ok(false);
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{LAUNCHER_README_NAME}.tmp.{}.{seq}", std::process::id()));
    let write_res = (|| -> io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(expected)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    let _ = gizlet_base::sync_dir(dir);
    Ok(true)
}

#[derive(Clone, Debug)]
struct CandidateFile {
    path: PathBuf,
    file_name: String,
    size: u64,
}

/// Maps `(lowercase_stem, lowercase_ext)` → deterministic best regular non-hidden file in `dir`.
fn scan_regular_files(dir: &Path) -> HashMap<(String, String), CandidateFile> {
    let mut map: HashMap<(String, String), CandidateFile> = HashMap::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return map;
    };
    for entry in entries.flatten() {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() || meta.len() == 0 {
            continue;
        }
        let Some((stem, ext)) = split_stem_ext(name) else {
            continue;
        };
        let key = (stem.to_ascii_lowercase(), ext.to_ascii_lowercase());
        let cand = CandidateFile { path, file_name: name.to_string(), size: meta.len() };
        match map.get(&key) {
            Some(existing) if existing.file_name <= cand.file_name => {}
            _ => {
                map.insert(key, cand);
            }
        }
    }
    map
}

fn split_stem_ext(name: &str) -> Option<(&str, &str)> {
    let dot = name.rfind('.')?;
    let stem = &name[..dot];
    let ext = &name[dot + 1..];
    if stem.is_empty() || ext.is_empty() {
        return None;
    }
    Some((stem, ext))
}

fn discover_bgm(dir: &Path, root_files: &HashMap<(String, String), CandidateFile>) -> Vec<MusicTrack> {
    for ext in BGM_EXTS {
        if let Some(cand) = root_files.get(&("bgm".to_string(), ext.to_string())) {
            if cand.size <= MAX_BGM_FILE_BYTES as u64 {
                return vec![MusicTrack::file(&cand.path)];
            }
        }
    }
    let bgm_dir = dir.join("bgm");
    let Ok(entries) = fs::read_dir(&bgm_dir) else {
        return Vec::new();
    };
    let mut tracks: Vec<(String, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > MAX_BGM_FILE_BYTES as u64 {
            continue;
        }
        let Some((_, ext)) = split_stem_ext(name) else {
            continue;
        };
        let ext_lower = ext.to_ascii_lowercase();
        if !BGM_EXTS.contains(&ext_lower.as_str()) {
            continue;
        }
        tracks.push((name.to_ascii_lowercase(), name.to_string(), path));
    }
    tracks.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    tracks.truncate(MAX_PLAYLIST_TRACKS);
    tracks.into_iter().map(|(_, _, p)| MusicTrack::file(p)).collect()
}

fn discover_sfx(
    sfx_files: &HashMap<(String, String), CandidateFile>,
    root_files: &HashMap<(String, String), CandidateFile>,
) -> Vec<(Sfx, &'static str, Vec<u8>)> {
    let mut out = Vec::new();
    for sfx in Sfx::ALL {
        let stem = sfx.name().to_string();
        let chosen = pick_sfx_candidate(&stem, sfx_files).or_else(|| pick_sfx_candidate(&stem, root_files));
        let Some((ext, cand)) = chosen else {
            continue;
        };
        if let Some(bytes) = read_bounded_file(&cand.path, MAX_SFX_OVERRIDE_BYTES) {
            out.push((sfx, ext, bytes));
        }
    }
    out
}

fn pick_sfx_candidate<'a>(
    stem: &str,
    files: &'a HashMap<(String, String), CandidateFile>,
) -> Option<(&'static str, &'a CandidateFile)> {
    for ext in SFX_EXTS {
        if let Some(cand) = files.get(&(stem.to_string(), ext.to_string())) {
            if cand.size <= MAX_SFX_OVERRIDE_BYTES as u64 {
                return Some((ext, cand));
            }
        }
    }
    None
}

fn open_regular_nonblocking(path: &Path) -> Option<File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = opts.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    Some(file)
}

fn read_bounded_file(path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
    let file = open_regular_nonblocking(path)?;
    let meta = file.metadata().ok()?;
    if meta.len() == 0 || meta.len() > max_bytes as u64 {
        return None;
    }
    let cap = usize::try_from(meta.len()).ok()?.min(max_bytes);
    let mut buf = Vec::with_capacity(cap);
    file.take(max_bytes as u64 + 1).read_to_end(&mut buf).ok()?;
    if buf.is_empty() || buf.len() > max_bytes {
        return None;
    }
    Some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(label: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("gizlet-custom-audio-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn readme_fits_in_single_minimum_exfat_cluster() {
        assert!(
            LAUNCHER_AUDIO_README.len() < 4096,
            "README.md ({} bytes) must fit in one 4 KiB exFAT cluster",
            LAUNCHER_AUDIO_README.len()
        );
        assert!(LAUNCHER_AUDIO_README.contains("GIZLETDATA/shared/launcher/"));
        for sfx in Sfx::ALL {
            assert!(
                LAUNCHER_AUDIO_README.contains(&format!("`{}`", sfx.name())),
                "README.md should document Sfx::{}",
                sfx.name()
            );
        }
    }

    #[test]
    fn sync_readme_creates_force_updates_and_preserves_other_files() {
        let dir = temp_dir("sync-readme");
        let launcher_dir = dir.join("shared/launcher");
        fs::create_dir_all(launcher_dir.join("sfx")).unwrap();
        fs::write(launcher_dir.join("bgm.mp3"), b"user-bgm").unwrap();
        fs::write(launcher_dir.join("sfx/confirm.wav"), b"user-sfx").unwrap();
        fs::write(launcher_dir.join("README.md"), b"stale readme").unwrap();

        // Outdated README.md is overwritten; user files stay intact.
        assert!(sync_launcher_readme_in(&launcher_dir).unwrap());
        assert_eq!(fs::read_to_string(launcher_dir.join("README.md")).unwrap(), LAUNCHER_AUDIO_README);
        assert_eq!(fs::read(launcher_dir.join("bgm.mp3")).unwrap(), b"user-bgm");
        assert_eq!(fs::read(launcher_dir.join("sfx/confirm.wav")).unwrap(), b"user-sfx");

        // Second sync is a no-op (returns false).
        assert!(!sync_launcher_readme_in(&launcher_dir).unwrap());

        // Missing README.md is recreated.
        fs::remove_file(launcher_dir.join("README.md")).unwrap();
        assert!(sync_launcher_readme_in(&launcher_dir).unwrap());
        assert_eq!(fs::read_to_string(launcher_dir.join("README.md")).unwrap(), LAUNCHER_AUDIO_README);

        // Tf1Volume helper writes into rw_root/shared/launcher/README.md.
        let tf1_pub = dir.join("tf1-pub");
        let tf1_rw = dir.join("tf1-rw");
        let tf1 = Tf1Volume::new(tf1_pub, tf1_rw.clone(), "uuid:TEST", "GIZLETDATA");
        assert!(sync_launcher_readme_on_tf1(&tf1).unwrap());
        assert_eq!(
            fs::read_to_string(tf1_rw.join("shared/launcher/README.md")).unwrap(),
            LAUNCHER_AUDIO_README
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn discovers_root_bgm_over_playlist_and_skips_hidden_or_unsupported() {
        let dir = temp_dir("bgm");
        fs::create_dir_all(dir.join("bgm")).unwrap();
        fs::write(dir.join("._bgm.mp3"), b"appledouble").unwrap();
        fs::write(dir.join("bgm.flac"), b"unsupported").unwrap();
        fs::write(dir.join("bgm/02-second.OGG"), b"track2").unwrap();
        fs::write(dir.join("bgm/01-first.mp3"), b"track1").unwrap();
        fs::write(dir.join("bgm/._00-junk.mp3"), b"junk").unwrap();
        fs::write(dir.join("bgm/notes.txt"), b"ignore").unwrap();

        // Without root bgm.*, playlist tracks are discovered sorted case-insensitively.
        let found = CustomAudio::discover_in(&dir);
        let paths: Vec<String> = found
            .bgm_tracks()
            .into_iter()
            .map(|t| match t {
                MusicTrack::File(p) => p.file_name().unwrap().to_string_lossy().into_owned(),
                MusicTrack::Memory { .. } => panic!("expected file track"),
            })
            .collect();
        assert_eq!(paths, vec!["01-first.mp3", "02-second.OGG"]);

        // Root bgm.wav takes precedence over bgm/ folder, and bgm.mp3 beats bgm.wav.
        fs::write(dir.join("BGM.WAV"), b"root-wav").unwrap();
        let found = CustomAudio::discover_in(&dir);
        assert_eq!(found.bgm_tracks().len(), 1);
        match &found.bgm_tracks()[0] {
            MusicTrack::File(p) => assert_eq!(p.file_name().unwrap(), "BGM.WAV"),
            MusicTrack::Memory { .. } => panic!("expected file track"),
        }

        fs::write(dir.join("bgm.mp3"), b"root-mp3").unwrap();
        let found = CustomAudio::discover_in(&dir);
        assert_eq!(found.bgm_tracks().len(), 1);
        match &found.bgm_tracks()[0] {
            MusicTrack::File(p) => assert_eq!(p.file_name().unwrap(), "bgm.mp3"),
            MusicTrack::Memory { .. } => panic!("expected file track"),
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn discovers_sfx_with_folder_and_extension_priority_and_size_limit() {
        let dir = temp_dir("sfx");
        fs::create_dir_all(dir.join("sfx")).unwrap();
        // sfx/ folder takes priority over root, and .wav takes priority over .ogg/.mp3.
        fs::write(dir.join("confirm.wav"), b"root-confirm").unwrap();
        fs::write(dir.join("sfx/confirm.mp3"), b"sub-mp3").unwrap();
        fs::write(dir.join("sfx/CONFIRM.WAV"), b"sub-wav").unwrap();
        // Root fallback works when sfx/ has no override for that cue.
        fs::write(dir.join("move.ogg"), b"root-move").unwrap();
        // AppleDouble hidden files and oversized files are ignored.
        fs::write(dir.join("sfx/._back.wav"), b"junk").unwrap();
        fs::write(dir.join("sfx/back.wav"), vec![1u8; MAX_SFX_OVERRIDE_BYTES + 1]).unwrap();
        // Empty files are ignored.
        fs::write(dir.join("sfx/open.wav"), b"").unwrap();

        let found = CustomAudio::discover_in(&dir);
        assert_eq!(found.sfx_count(), 2);
        assert_eq!(found.sfx_overrides[0], (Sfx::Move, "ogg", b"root-move".to_vec()));
        assert_eq!(found.sfx_overrides[1], (Sfx::Confirm, "wav", b"sub-wav".to_vec()));

        let _ = fs::remove_dir_all(&dir);
    }
}
