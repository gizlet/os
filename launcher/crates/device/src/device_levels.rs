//! Device-wide backlight brightness and output volume persistence under
//! `<prefix>/device/settings/`.
//!
//! Because Gizlet OS mounts `/var` over a RAM tmpfs overlay, Debian's
//! `systemd-backlight@` and `alsa-restore` lose state on every reboot. Keeping
//! normalized brightness (`device/settings/brightness`) and output volumes
//! (`device/settings/audio-volumes.json`) on `/data` preserves user levels across
//! reboots, power cuts, USB Audio hotplugs, and OTA updates without reflashing
//! the read-only rootfs.

use gizlet_base::BgWriter;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Lowest persisted brightness percentage, matching `SysfsBacklight`'s 5% floor
/// so a corrupted or zero file can never leave the handheld with a black screen.
pub const BRIGHTNESS_MIN_PERCENT: u8 = 5;
pub const BRIGHTNESS_MAX_PERCENT: u8 = 100;

/// Maximum number of per-USB-device volume records kept in `audio-volumes.json`.
pub const MAX_USB_VOLUMES: usize = 32;

/// Per-boot stamps in `/run` (tmpfs) ensuring boot restoration happens at most
/// once per boot and never overrides runtime adjustments when the Launcher
/// restarts after an app exits.
pub const BRIGHTNESS_RESTORED_STAMP: &str = "/run/gizlet-brightness.restored";
pub const VOLUME_RESTORED_STAMP: &str = "/run/gizlet-volume.restored";

const STORE_VERSION: u32 = 1;

pub fn brightness_path(prefix: &Path) -> PathBuf {
    prefix.join("device/settings/brightness")
}

pub fn audio_volumes_path(prefix: &Path) -> PathBuf {
    prefix.join("device/settings/audio-volumes.json")
}

/// Per-boot stamp path for brightness restoration: `/run/gizlet-brightness.restored`
/// on real Gizlet OS (`/data`) so it agrees with `gizlet-switch apply-brightness`,
/// and under `prefix/device/settings/` for isolated `GIZLET_PREFIX` test runs.
pub fn brightness_stamp_path(prefix: &Path) -> PathBuf {
    if cfg!(feature = "gizlet-os") && gizlet_base::paths::is_system_data_root(prefix) {
        PathBuf::from(BRIGHTNESS_RESTORED_STAMP)
    } else {
        prefix.join("device/settings/.brightness.restored")
    }
}

/// Per-boot stamp path for onboard volume restoration.
pub fn volume_stamp_path(prefix: &Path) -> PathBuf {
    if cfg!(feature = "gizlet-os") && gizlet_base::paths::is_system_data_root(prefix) {
        PathBuf::from(VOLUME_RESTORED_STAMP)
    } else {
        prefix.join("device/settings/.volume.restored")
    }
}

/// Converts a 0.0–1.0 brightness fraction to a clamped 5–100 integer percentage.
pub fn quantize_brightness(value: f32) -> u8 {
    if !value.is_finite() {
        return BRIGHTNESS_MIN_PERCENT;
    }
    ((value.clamp(0.0, 1.0) * 100.0).round() as u8)
        .clamp(BRIGHTNESS_MIN_PERCENT, BRIGHTNESS_MAX_PERCENT)
}

/// Parses a single-line non-negative integer percentage and clamps it to 5–100.
/// Matches `gizlet-switch apply-brightness` so Rust and POSIX sh agree on every
/// edge case (leading zeros, huge values, non-numeric noise).
pub fn parse_brightness(text: &str) -> Option<u8> {
    let token = text.lines().next()?.trim();
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let stripped = token.trim_start_matches('0');
    if stripped.is_empty() {
        return Some(BRIGHTNESS_MIN_PERCENT);
    }
    if stripped.len() > 3 {
        return Some(BRIGHTNESS_MAX_PERCENT);
    }
    let parsed: u16 = stripped.parse().ok()?;
    Some((parsed.min(u16::from(BRIGHTNESS_MAX_PERCENT)) as u8).max(BRIGHTNESS_MIN_PERCENT))
}

pub fn format_brightness(percent: u8) -> Vec<u8> {
    format!(
        "{}\n",
        percent.clamp(BRIGHTNESS_MIN_PERCENT, BRIGHTNESS_MAX_PERCENT)
    )
    .into_bytes()
}

pub fn load_brightness(prefix: &Path) -> Option<u8> {
    let text = fs::read_to_string(brightness_path(prefix)).ok()?;
    parse_brightness(&text)
}

/// Scales a persisted percentage (5–100) into raw sysfs backlight ticks using
/// the same rounded integer formula as `gizlet-switch apply-brightness`.
pub fn raw_backlight_value(percent: u8, max_brightness: u32) -> u32 {
    let pct = u64::from(percent.clamp(BRIGHTNESS_MIN_PERCENT, BRIGHTNESS_MAX_PERCENT));
    let max = u64::from(max_brightness.max(1));
    let min = (max / 20).max(1);
    ((pct * max + 50) / 100).clamp(min, max) as u32
}

/// Records that a boot-time restore has already completed (or been superseded
/// by an explicit user change) during this boot.
pub fn mark_restored(stamp: &Path) {
    if stamp.exists() {
        return;
    }
    if let Some(dir) = stamp.parent() {
        if !dir.as_os_str().is_empty() && !dir.is_dir() {
            let _ = gizlet_base::users::create_traversable_parents(stamp);
        }
    }
    let _ = OpenOptions::new().create(true).write(true).open(stamp);
}

/// Applies the saved brightness once per boot when `stamp` is absent.
/// Returns `true` only when a saved value was present and `apply` succeeded;
/// failures leave `stamp` absent so a later stage can retry.
pub fn restore_brightness_once<F>(prefix: &Path, stamp: &Path, apply: F) -> bool
where
    F: FnOnce(f32) -> Result<(), String>,
{
    if stamp.exists() {
        return false;
    }
    let Some(percent) = load_brightness(prefix) else {
        return false;
    };
    if apply(f32::from(percent) / 100.0).is_ok() {
        mark_restored(stamp);
        true
    } else {
        false
    }
}

/// Persisted output volume for a single audio target.
///
/// When `muted` is true, the mixer is driven to `0.0` while `level` retains the
/// remembered pre-mute percentage so pressing Mute again after reboot restores
/// the previous volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedVolume {
    pub level: u8,
    #[serde(default)]
    pub muted: bool,
}

impl SavedVolume {
    pub fn new(level: u8, muted: bool) -> Self {
        Self { level: level.min(100), muted }
    }

    pub fn from_fraction(value: f32, muted: bool) -> Self {
        let level = if value.is_finite() {
            (value.clamp(0.0, 1.0) * 100.0).round() as u8
        } else {
            0
        };
        Self::new(level, muted)
    }

    pub fn sanitized(self) -> Self {
        Self { level: self.level.min(100), muted: self.muted }
    }

    /// Mixer fraction to apply to hardware (`0.0` while muted).
    pub fn effective_level(self) -> f32 {
        if self.muted {
            0.0
        } else {
            f32::from(self.level.min(100)) / 100.0
        }
    }

    /// Remembered 5%-grid step (1–20) when muted at a non-zero level.
    pub fn remembered_step(self) -> Option<u8> {
        if self.muted && self.level > 0 {
            Some(((f32::from(self.level.min(100)) / 5.0).round() as u8).clamp(1, 20))
        } else {
            None
        }
    }
}

/// Where the level a muted Bluetooth device comes back to is kept until the handheld restarts: such
/// a device keeps its own volume, so the stores here keep none of it. The system UI service writes
/// it as it mutes (its Mute key, or an app's `device.set_muted` through it), as does the host proxy
/// when the service is not there, and the service reads it back after it restarts.
pub const BLUETOOTH_MUTED: &str = "/run/gizlet/bluetooth-muted";

/// `device` (Bluetooth MAC address) muted, with the level to come back to; none when it is not.
pub fn bluetooth_muted(path: &Path, device: &str) -> Option<SavedVolume> {
    let text = fs::read_to_string(path).ok()?;
    let (muted, level) = text.trim().split_once(' ')?;
    let level = level.parse().ok().filter(|_| muted == device)?;
    Some(SavedVolume::new(level, true))
}

/// Keeps `saved` for `device`: its level while muted; once it is not, `path` no longer names it.
pub fn keep_bluetooth_muted(path: &Path, device: &str, saved: SavedVolume) {
    let kept = if saved.muted {
        gizlet_base::write_atomic(path, format!("{device} {}\n", saved.level).as_bytes())
    } else if bluetooth_muted(path, device).is_some() {
        fs::remove_file(path)
    } else {
        Ok(())
    };
    if let Err(error) = kept {
        eprintln!("gizlet: cannot keep the Bluetooth volume to unmute to: {error}");
    }
}

/// Canonicalizes a USB Audio `vid:pid` identifier (lowercase `xxxx:xxxx`).
pub fn normalize_usbid(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() != 9 || bytes[4] != b':' {
        return None;
    }
    if bytes[..4].iter().chain(&bytes[5..]).all(|b| b.is_ascii_hexdigit()) {
        Some(trimmed.to_ascii_lowercase())
    } else {
        None
    }
}

fn default_version() -> u32 {
    STORE_VERSION
}

/// Persisted output volumes for onboard ALSA (speaker & 3.5 mm headphones
/// independently) and USB Audio devices.
/// Bluetooth A2DP speaker volumes are persisted by WirePlumber in
/// `/var/lib/wireplumber` (bind-mounted from `/data/device/settings/wireplumber`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioVolumeStore {
    #[serde(default = "default_version")]
    pub version: u32,
    /// Legacy pre-split onboard volume (migrated into `speaker` & `headphone`
    /// when reading older files, and kept mirrored with `speaker` on write).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onboard: Option<SavedVolume>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<SavedVolume>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headphone: Option<SavedVolume>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub usb: BTreeMap<String, SavedVolume>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    usb_recent: Vec<String>,
}

impl Default for AudioVolumeStore {
    fn default() -> Self {
        Self {
            version: STORE_VERSION,
            onboard: None,
            speaker: None,
            headphone: None,
            usb: BTreeMap::new(),
            usb_recent: Vec::new(),
        }
    }
}

impl AudioVolumeStore {
    pub fn load(prefix: &Path) -> Self {
        let Ok(bytes) = fs::read(audio_volumes_path(prefix)) else {
            return Self::default();
        };
        Self::parse(&bytes)
    }

    pub fn parse(bytes: &[u8]) -> Self {
        let Ok(raw) = serde_json::from_slice::<Self>(bytes) else {
            return Self::default();
        };
        let legacy_onboard = raw.onboard.map(SavedVolume::sanitized);
        let (speaker, headphone) = if raw.speaker.is_none() && raw.headphone.is_none() {
            // Migrate pre-split `audio-volumes.json` once so both speaker and
            // headphones inherit the user's prior single onboard level until
            // adjusted independently.
            (legacy_onboard, legacy_onboard)
        } else {
            (
                raw.speaker.map(SavedVolume::sanitized),
                raw.headphone.map(SavedVolume::sanitized),
            )
        };
        let mut store = Self {
            version: STORE_VERSION,
            onboard: legacy_onboard,
            speaker,
            headphone,
            usb: BTreeMap::new(),
            usb_recent: Vec::new(),
        };
        for (k, v) in raw.usb {
            if let Some(norm) = normalize_usbid(&k) {
                store.usb.insert(norm, v.sanitized());
            }
        }
        for k in raw.usb_recent {
            if let Some(norm) = normalize_usbid(&k) {
                if store.usb.contains_key(&norm) && !store.usb_recent.contains(&norm) {
                    store.usb_recent.push(norm);
                }
            }
        }
        for k in store.usb.keys() {
            if !store.usb_recent.contains(k) {
                store.usb_recent.push(k.clone());
            }
        }
        store.enforce_usb_cap(None);
        store
    }

    pub fn usb(&self, usbid: &str) -> Option<SavedVolume> {
        let key = normalize_usbid(usbid)?;
        self.usb.get(&key).copied()
    }

    /// Returns the remembered onboard volume for the requested analog output
    /// (`true` = 3.5 mm headphones, `false` = internal speaker).
    pub fn onboard_for(&self, headphones: bool) -> Option<SavedVolume> {
        if headphones {
            self.headphone
        } else {
            self.speaker
        }
    }

    pub fn set_speaker(&mut self, vol: SavedVolume) {
        let s = vol.sanitized();
        self.speaker = Some(s);
        self.onboard = Some(s);
    }

    pub fn set_headphone(&mut self, vol: SavedVolume) {
        self.headphone = Some(vol.sanitized());
    }

    pub fn set_onboard_for(&mut self, headphones: bool, vol: SavedVolume) {
        if headphones {
            self.set_headphone(vol);
        } else {
            self.set_speaker(vol);
        }
    }

    pub fn set_onboard(&mut self, vol: SavedVolume) {
        self.set_speaker(vol);
    }

    pub fn set_usb(&mut self, usbid: &str, vol: SavedVolume) -> bool {
        let Some(key) = normalize_usbid(usbid) else {
            return false;
        };
        self.usb.insert(key.clone(), vol.sanitized());
        self.usb_recent.retain(|k| k != &key);
        self.usb_recent.push(key.clone());
        self.enforce_usb_cap(Some(&key));
        true
    }

    fn enforce_usb_cap(&mut self, keep: Option<&str>) {
        while self.usb.len() > MAX_USB_VOLUMES {
            let victim = self
                .usb_recent
                .iter()
                .position(|k| keep != Some(k.as_str()))
                .map(|idx| self.usb_recent.remove(idx))
                .or_else(|| {
                    self.usb
                        .keys()
                        .find(|k| keep != Some(k.as_str()))
                        .cloned()
                });
            let Some(victim) = victim else { break };
            self.usb.remove(&victim);
            self.usb_recent.retain(|k| k != &victim);
        }
    }
}

pub fn saved_usb_volume(prefix: &Path, usbid: &str) -> Option<SavedVolume> {
    AudioVolumeStore::load(prefix).usb(usbid)
}

pub fn saved_usb_volume_in_device_dir(device_dir: &Path, usbid: &str) -> Option<SavedVolume> {
    let bytes = fs::read(device_dir.join("settings/audio-volumes.json")).ok()?;
    AudioVolumeStore::parse(&bytes).usb(usbid)
}

/// Applies the saved onboard volume for the active jack state (`headphones`)
/// once per boot when `stamp` is absent.
/// Returns `Some(saved)` when applied so `gizlet-system-ui` can hydrate its
/// mute memory; failures leave `stamp` absent for a later retry.
pub fn restore_onboard_volume_for_once<F>(
    prefix: &Path,
    stamp: &Path,
    headphones: bool,
    apply: F,
) -> Option<SavedVolume>
where
    F: FnOnce(f32) -> Result<(), String>,
{
    if stamp.exists() {
        return None;
    }
    let saved = AudioVolumeStore::load(prefix).onboard_for(headphones)?;
    if apply(saved.effective_level()).is_ok() {
        mark_restored(stamp);
        Some(saved)
    } else {
        None
    }
}

/// Applies the saved speaker onboard volume once per boot when `stamp` is absent.
pub fn restore_onboard_volume_once<F>(prefix: &Path, stamp: &Path, apply: F) -> Option<SavedVolume>
where
    F: FnOnce(f32) -> Result<(), String>,
{
    restore_onboard_volume_for_once(prefix, stamp, false, apply)
}

/// Shared once-per-boot OTA fallback restoring backlight brightness, onboard
/// ALSA volume, and persisted manual time. Skips `/dev/input` jack probing
/// completely once the per-boot volume stamp is already present so app-exit
/// restarts pay near-zero overhead.
#[cfg(all(target_os = "linux", feature = "gizlet-os"))]
pub fn restore_all_once(prefix: &Path) {
    if std::env::var_os("GIZLET_FAKE_DEVICES").is_some_and(|v| v == "1") {
        return;
    }
    let brightness_stamp = brightness_stamp_path(prefix);
    if !brightness_stamp.exists() {
        restore_brightness_once(prefix, &brightness_stamp, |v| {
            let mut bl = crate::backlight::Backlight::detect().map_err(|m| format!("{m:?}"))?;
            bl.set(v)
        });
    }
    let volume_stamp = volume_stamp_path(prefix);
    if !volume_stamp.exists() {
        let headphones = crate::audio_volume::JackSwitch::default().headphones_inserted();
        restore_onboard_volume_for_once(prefix, &volume_stamp, headphones, |v| {
            crate::audio_volume::set_onboard_volume(v)
        });
    }
    gizlet_base::manual_time::restore_once(prefix);
}

fn volume_lock_path(prefix: &Path) -> PathBuf {
    if cfg!(feature = "gizlet-os") && gizlet_base::paths::is_system_data_root(prefix) {
        PathBuf::from("/run/gizlet/audio-volumes.lock")
    } else {
        prefix.join("device/settings/.audio-volumes.lock")
    }
}

struct VolumeLock {
    #[cfg(unix)]
    _file: File,
    #[cfg(not(unix))]
    _guard: std::sync::MutexGuard<'static, ()>,
}

impl VolumeLock {
    fn acquire(prefix: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let path = volume_lock_path(prefix);
            let _ = gizlet_base::users::create_traversable_parents(&path);
            let file = OpenOptions::new().create(true).write(true).open(&path)?;
            loop {
                let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
                if rc == 0 {
                    return Ok(Self { _file: file });
                }
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::Interrupted {
                    return Err(err);
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = prefix;
            static LOCK: Mutex<()> = Mutex::new(());
            Ok(Self { _guard: LOCK.lock().unwrap_or_else(|e| e.into_inner()) })
        }
    }
}

/// Atomically merges `speaker`, `headphone`, and/or `usb` entries into
/// `audio-volumes.json` under a cross-process `flock`, preserving unrelated keys
/// written by another process (`gizlet-launcher` vs `gizlet-system-ui`).
pub fn update_volumes_locked_split(
    prefix: &Path,
    speaker: Option<SavedVolume>,
    headphone: Option<SavedVolume>,
    usb: &BTreeMap<String, SavedVolume>,
) -> io::Result<()> {
    if speaker.is_none() && headphone.is_none() && usb.is_empty() {
        return Ok(());
    }
    let _lock = VolumeLock::acquire(prefix)?;
    let mut store = AudioVolumeStore::load(prefix);
    if let Some(v) = speaker {
        store.set_speaker(v);
    }
    if let Some(v) = headphone {
        store.set_headphone(v);
    }
    for (id, v) in usb {
        store.set_usb(id, *v);
    }
    let bytes = serde_json::to_vec_pretty(&store).map_err(io::Error::other)?;
    gizlet_base::write_atomic(&audio_volumes_path(prefix), &bytes)
}

/// Atomically merges `onboard` (speaker) and/or `usb` entries into `audio-volumes.json`.
pub fn update_volumes_locked(
    prefix: &Path,
    onboard: Option<SavedVolume>,
    usb: &BTreeMap<String, SavedVolume>,
) -> io::Result<()> {
    update_volumes_locked_split(prefix, onboard, None, usb)
}

#[derive(Default)]
struct PendingVolumes {
    speaker: Option<SavedVolume>,
    headphone: Option<SavedVolume>,
    usb: BTreeMap<String, SavedVolume>,
    scheduled: bool,
}

/// Non-blocking, coalesced persistence handle shared by `gizlet-launcher`
/// (`system-fast` worker) and `gizlet-system-ui`.
#[derive(Clone)]
pub struct LevelPersister {
    prefix: PathBuf,
    writer: Arc<BgWriter>,
    brightness_stamp: PathBuf,
    volume_stamp: PathBuf,
    pending_volumes: Arc<Mutex<PendingVolumes>>,
}

impl LevelPersister {
    pub fn new(prefix: PathBuf, writer: Arc<BgWriter>) -> Self {
        let brightness_stamp = brightness_stamp_path(&prefix);
        let volume_stamp = volume_stamp_path(&prefix);
        Self::with_stamps(prefix, writer, brightness_stamp, volume_stamp)
    }

    pub fn with_stamps(
        prefix: PathBuf,
        writer: Arc<BgWriter>,
        brightness_stamp: PathBuf,
        volume_stamp: PathBuf,
    ) -> Self {
        Self {
            prefix,
            writer,
            brightness_stamp,
            volume_stamp,
            pending_volumes: Arc::new(Mutex::new(PendingVolumes::default())),
        }
    }

    pub fn flush(&self) {
        self.writer.flush();
    }

    pub fn save_brightness(&self, value: f32) {
        let percent = quantize_brightness(value);
        self.save_brightness_percent(percent);
    }

    pub fn save_brightness_percent(&self, percent: u8) {
        mark_restored(&self.brightness_stamp);
        self.writer
            .write_atomic(brightness_path(&self.prefix), format_brightness(percent));
    }

    pub fn save_speaker_volume(&self, vol: SavedVolume) {
        mark_restored(&self.volume_stamp);
        let should_schedule = {
            let mut pending = self.pending_volumes.lock().unwrap_or_else(|e| e.into_inner());
            pending.speaker = Some(vol.sanitized());
            if pending.scheduled {
                false
            } else {
                pending.scheduled = true;
                true
            }
        };
        if should_schedule {
            self.schedule_volume_flush();
        }
    }

    pub fn save_headphone_volume(&self, vol: SavedVolume) {
        mark_restored(&self.volume_stamp);
        let should_schedule = {
            let mut pending = self.pending_volumes.lock().unwrap_or_else(|e| e.into_inner());
            pending.headphone = Some(vol.sanitized());
            if pending.scheduled {
                false
            } else {
                pending.scheduled = true;
                true
            }
        };
        if should_schedule {
            self.schedule_volume_flush();
        }
    }

    pub fn save_onboard_volume_for(&self, headphones: bool, vol: SavedVolume) {
        if headphones {
            self.save_headphone_volume(vol);
        } else {
            self.save_speaker_volume(vol);
        }
    }

    pub fn save_onboard_volume(&self, vol: SavedVolume) {
        self.save_speaker_volume(vol);
    }

    pub fn save_usb_volume(&self, usbid: &str, vol: SavedVolume) {
        let Some(norm) = normalize_usbid(usbid) else {
            return;
        };
        let should_schedule = {
            let mut pending = self.pending_volumes.lock().unwrap_or_else(|e| e.into_inner());
            pending.usb.insert(norm, vol.sanitized());
            if pending.scheduled {
                false
            } else {
                pending.scheduled = true;
                true
            }
        };
        if should_schedule {
            self.schedule_volume_flush();
        }
    }

    fn schedule_volume_flush(&self) {
        let prefix = self.prefix.clone();
        let pending = Arc::clone(&self.pending_volumes);
        self.writer.run_job(move || {
            loop {
                let (speaker, headphone, usb) = {
                    let mut guard = pending.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.speaker.is_none() && guard.headphone.is_none() && guard.usb.is_empty() {
                        guard.scheduled = false;
                        return Ok(());
                    }
                    (
                        guard.speaker.take(),
                        guard.headphone.take(),
                        std::mem::take(&mut guard.usb),
                    )
                };
                if let Err(err) = update_volumes_locked_split(&prefix, speaker, headphone, &usb) {
                    let mut guard = pending.lock().unwrap_or_else(|e| e.into_inner());
                    guard.scheduled = false;
                    return Err(err);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gizlet-device-levels-{}-{}-{}",
            tag,
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_muted_bluetooth_device_keeps_its_level_until_it_is_unmuted() {
        let dir = temp_dir("bt-muted");
        let path = dir.join("bluetooth-muted");
        let headset = "00:11:22:33:44:55";
        let other = "66:77:88:99:AA:BB";
        assert_eq!(bluetooth_muted(&path, headset), None);
        keep_bluetooth_muted(&path, headset, SavedVolume::new(40, true));
        assert_eq!(bluetooth_muted(&path, headset), Some(SavedVolume::new(40, true)));
        assert_eq!(bluetooth_muted(&path, other), None, "another device is not muted");
        keep_bluetooth_muted(&path, other, SavedVolume::new(70, false));
        assert_eq!(bluetooth_muted(&path, headset), Some(SavedVolume::new(40, true)), "another unmuted keeps this one's");
        keep_bluetooth_muted(&path, headset, SavedVolume::new(40, false));
        assert_eq!(bluetooth_muted(&path, headset), None);
        assert!(!path.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn brightness_parses_clamps_and_scales_matching_shell() {
        assert_eq!(parse_brightness("65\n"), Some(65));
        assert_eq!(parse_brightness("  08 \n"), Some(8));
        assert_eq!(parse_brightness("0\n"), Some(5));
        assert_eq!(parse_brightness("000\n"), Some(5));
        assert_eq!(parse_brightness("3\n"), Some(5));
        assert_eq!(parse_brightness("105\n"), Some(100));
        assert_eq!(parse_brightness("99999999999999999999\n"), Some(100));
        assert_eq!(parse_brightness(""), None);
        assert_eq!(parse_brightness("-10\n"), None);
        assert_eq!(parse_brightness("abc\n"), None);

        assert_eq!(quantize_brightness(0.0), 5);
        assert_eq!(quantize_brightness(f32::NAN), 5);
        assert_eq!(quantize_brightness(0.654), 65);
        assert_eq!(quantize_brightness(1.4), 100);

        // Matches ((pct * max + 50) / 100).clamp((max / 20).max(1), max)
        assert_eq!(raw_backlight_value(65, 255), 166);
        assert_eq!(raw_backlight_value(5, 255), 13);
        assert_eq!(raw_backlight_value(100, 255), 255);
        assert_eq!(raw_backlight_value(50, 100), 50);
        assert_eq!(raw_backlight_value(0, 100), 5);
        assert_eq!(raw_backlight_value(5, 10), 1);
    }

    #[test]
    fn restore_brightness_once_respects_stamp_and_retries_after_error() {
        let dir = temp_dir("bright-restore");
        let stamp = dir.join("brightness.restored");

        // No saved file yet: does not apply and does not stamp.
        let mut calls = 0;
        assert!(!restore_brightness_once(&dir, &stamp, |_| {
            calls += 1;
            Ok(())
        }));
        assert_eq!(calls, 0);
        assert!(!stamp.exists());

        gizlet_base::write_atomic(&brightness_path(&dir), &format_brightness(35)).unwrap();

        // Hardware failure leaves stamp absent so a later stage can retry.
        assert!(!restore_brightness_once(&dir, &stamp, |_| {
            calls += 1;
            Err("no backlight yet".into())
        }));
        assert_eq!(calls, 1);
        assert!(!stamp.exists());

        // Successful restore writes stamp and suppresses subsequent calls.
        let mut applied = None;
        assert!(restore_brightness_once(&dir, &stamp, |v| {
            calls += 1;
            applied = Some(v);
            Ok(())
        }));
        assert_eq!(calls, 2);
        assert!((applied.unwrap() - 0.35).abs() < 1e-6);
        assert!(stamp.exists());

        assert!(!restore_brightness_once(&dir, &stamp, |_| {
            calls += 1;
            Ok(())
        }));
        assert_eq!(calls, 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn volume_store_round_trips_mute_and_enforces_usb_cap() {
        let dir = temp_dir("vol-store");
        let mut usb = BTreeMap::new();
        usb.insert("3302:29E3".into(), SavedVolume::new(60, false));
        usb.insert("05AC:110A".into(), SavedVolume::new(35, true));
        usb.insert("not-a-usbid".into(), SavedVolume::new(90, false));
        update_volumes_locked(&dir, Some(SavedVolume::new(45, true)), &usb).unwrap();

        let loaded = AudioVolumeStore::load(&dir);
        assert_eq!(loaded.onboard, Some(SavedVolume::new(45, true)));
        assert_eq!(loaded.onboard.unwrap().effective_level(), 0.0);
        assert_eq!(loaded.onboard.unwrap().remembered_step(), Some(9));
        assert_eq!(loaded.usb("3302:29e3"), Some(SavedVolume::new(60, false)));
        assert_eq!(loaded.usb("05ac:110a"), Some(SavedVolume::new(35, true)));
        assert_eq!(loaded.usb.len(), 2);

        // Enforce 32-entry LRU cap while keeping the most recent entries.
        let mut batch = BTreeMap::new();
        for i in 0..40u16 {
            batch.insert(format!("1234:{i:04x}"), SavedVolume::new((i as u8 % 100).max(5), false));
        }
        update_volumes_locked(&dir, None, &batch).unwrap();
        let capped = AudioVolumeStore::load(&dir);
        assert_eq!(capped.usb.len(), MAX_USB_VOLUMES);
        assert!(capped.usb("1234:0027").is_some());
        // Onboard entry survived the USB-only update.
        assert_eq!(capped.onboard, Some(SavedVolume::new(45, true)));

        // Corrupt file falls back cleanly to empty defaults.
        fs::write(audio_volumes_path(&dir), b"{bad json").unwrap();
        assert_eq!(AudioVolumeStore::load(&dir), AudioVolumeStore::default());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_locked_updates_preserve_sibling_keys() {
        let dir = temp_dir("vol-concurrent");
        let d1 = dir.clone();
        let d2 = dir.clone();

        let t1 = std::thread::spawn(move || {
            for i in 1..=20u8 {
                update_volumes_locked(&d1, Some(SavedVolume::new(i * 5, false)), &BTreeMap::new()).unwrap();
            }
        });
        let t2 = std::thread::spawn(move || {
            for i in 1..=20u8 {
                let mut usb = BTreeMap::new();
                usb.insert("3302:29e3".into(), SavedVolume::new((i * 4).min(100), false));
                update_volumes_locked(&d2, None, &usb).unwrap();
            }
        });
        t1.join().unwrap();
        t2.join().unwrap();

        let final_store = AudioVolumeStore::load(&dir);
        assert_eq!(final_store.onboard, Some(SavedVolume::new(100, false)));
        assert_eq!(final_store.usb("3302:29e3"), Some(SavedVolume::new(80, false)));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn level_persister_coalesces_writes_and_sets_stamps() {
        let dir = temp_dir("persister");
        let b_stamp = dir.join("b.restored");
        let v_stamp = dir.join("v.restored");
        let writer = Arc::new(BgWriter::start());
        let persister = LevelPersister::with_stamps(
            dir.clone(),
            Arc::clone(&writer),
            b_stamp.clone(),
            v_stamp.clone(),
        );

        for pct in [0.2, 0.4, 0.6, 0.75] {
            persister.save_brightness(pct);
        }
        for lvl in [10, 20, 30, 55] {
            persister.save_onboard_volume(SavedVolume::new(lvl, false));
        }
        persister.save_usb_volume("05ac:110a", SavedVolume::new(40, true));
        persister.flush();

        assert!(b_stamp.exists());
        assert!(v_stamp.exists());
        assert_eq!(load_brightness(&dir), Some(75));
        let store = AudioVolumeStore::load(&dir);
        assert_eq!(store.onboard, Some(SavedVolume::new(55, false)));
        assert_eq!(store.usb("05ac:110a"), Some(SavedVolume::new(40, true)));

        // Restoring onboard volume respects its stamp.
        let _ = fs::remove_file(&v_stamp);
        let mut applied = None;
        let restored = restore_onboard_volume_once(&dir, &v_stamp, |v| {
            applied = Some(v);
            Ok(())
        });
        assert_eq!(restored, Some(SavedVolume::new(55, false)));
        assert!((applied.unwrap() - 0.55).abs() < 1e-6);
        assert!(v_stamp.exists());
        assert_eq!(restore_onboard_volume_once(&dir, &v_stamp, |_| Ok(())), None);

        // Non-/data prefixes keep per-boot stamps isolated under prefix/device/settings/.
        assert_eq!(brightness_stamp_path(&dir), dir.join("device/settings/.brightness.restored"));
        assert_eq!(volume_stamp_path(&dir), dir.join("device/settings/.volume.restored"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn speaker_and_headphone_volumes_persist_independently_and_migrate_legacy_onboard() {
        // Legacy pre-split file migrates into both speaker and headphone on load.
        let legacy = AudioVolumeStore::parse(
            br#"{"version":1,"onboard":{"level":60,"muted":false}}"#,
        );
        assert_eq!(legacy.speaker, Some(SavedVolume::new(60, false)));
        assert_eq!(legacy.headphone, Some(SavedVolume::new(60, false)));
        assert_eq!(legacy.onboard_for(false), Some(SavedVolume::new(60, false)));
        assert_eq!(legacy.onboard_for(true), Some(SavedVolume::new(60, false)));

        // Saving speaker alone on a fresh store must NOT leak into headphone.
        let dir = temp_dir("vol-split");
        let writer = Arc::new(BgWriter::start());
        let persister = LevelPersister::with_stamps(
            dir.clone(),
            Arc::clone(&writer),
            dir.join("b.restored"),
            dir.join("v.restored"),
        );
        persister.save_speaker_volume(SavedVolume::new(85, false));
        persister.flush();
        let after_spk = AudioVolumeStore::load(&dir);
        assert_eq!(after_spk.onboard_for(false), Some(SavedVolume::new(85, false)));
        assert_eq!(after_spk.onboard_for(true), None);

        // Saving headphone independently preserves speaker.
        persister.save_headphone_volume(SavedVolume::new(30, false));
        persister.flush();
        let after_both = AudioVolumeStore::load(&dir);
        assert_eq!(after_both.onboard_for(false), Some(SavedVolume::new(85, false)));
        assert_eq!(after_both.onboard_for(true), Some(SavedVolume::new(30, false)));

        // Boot restore selects the active jack's independent volume.
        let stamp = dir.join("v-hp.restored");
        let mut applied = None;
        let restored = restore_onboard_volume_for_once(&dir, &stamp, true, |v| {
            applied = Some(v);
            Ok(())
        });
        assert_eq!(restored, Some(SavedVolume::new(30, false)));
        assert!((applied.unwrap() - 0.30).abs() < 1e-6);

        let _ = fs::remove_dir_all(&dir);
    }
}
