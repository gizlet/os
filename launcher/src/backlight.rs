//! The panel's backlight in sysfs (`/sys/class/backlight/*`), shared by the Launcher's
//! settings, the system UI service's menu and the host proxy of `gizlet run`. It needs no
//! raylib or Mesa, so the CLI can set the brightness without them.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Why there is no backlight to drive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Missing {
    /// No `/sys/class/backlight` device.
    NoHardware,
    /// One is there, but cannot be read.
    Error(String),
}

/// The first backlight device, with its `brightness` file kept open.
pub struct Backlight {
    path: PathBuf,
    bl_power_path: PathBuf,
    file: Option<File>,
    max: u32,
}

/// Converts a 0.0–1.0 fraction into a clamped hardware backlight tick (`min_raw..=max`).
/// Never returns 0, as a black screen looks like a dead device.
pub fn target_raw(value: f32, max: u32) -> u32 {
    let max = max.max(1);
    let min = (max / 20).max(1);
    let clamped = if value.is_finite() { value.clamp(0.0, 1.0) } else { 0.0 };
    ((clamped * max as f32).round() as u32).clamp(min, max)
}

/// Computes the next raw backlight tick when moving toward `target` (0.0–1.0) in `direction`
/// (`> 0` brighter, `< 0` dimmer, `0` absolute set) with floor `min_fraction`.
///
/// On coarse backlights (such as a 12-level DTS table where `max_brightness = 11`), rounding a
/// small percentage step can map straight back onto `current_raw`. When `direction != 0` and
/// rounding stalls without reaching the boundary, advances by 1 hardware tick in `direction`.
pub fn directed_raw(current_raw: u32, max: u32, target: f32, direction: i8, min_fraction: f32) -> u32 {
    let max = max.max(1);
    let hw_min = (max / 20).max(1);
    let min_frac = if min_fraction.is_finite() { min_fraction.clamp(0.0, 1.0) } else { 0.0 };
    let floor_raw = ((min_frac * max as f32).round() as u32).clamp(hw_min, max);
    let cur = current_raw.min(max);
    if direction < 0 && cur <= floor_raw {
        return if cur == 0 { hw_min } else { cur };
    }
    if direction > 0 && cur >= max {
        return max;
    }
    let mut raw = target_raw(target, max).clamp(floor_raw, max);
    if direction > 0 && raw <= cur {
        raw = (cur + 1).min(max);
    } else if direction < 0 && raw >= cur {
        raw = cur.saturating_sub(1).max(floor_raw);
    }
    raw
}

/// Computes the next raw backlight tick for a relative step `delta` (e.g. `±0.05` or `±0.10`),
/// snapping to the Launcher's 5% grid while guaranteeing at least `±1` hardware tick on coarse
/// backlights so stepping never deadlocks under `round()` quantization.
pub fn step_raw(current_raw: u32, max: u32, delta: f32, min_fraction: f32) -> u32 {
    let max = max.max(1);
    let hw_min = (max / 20).max(1);
    let cur = current_raw.min(max);
    if !delta.is_finite() || delta == 0.0 {
        return cur.clamp(hw_min, max);
    }
    let min_frac = if min_fraction.is_finite() { min_fraction.clamp(0.0, 1.0) } else { 0.0 };
    let cur_frac = cur as f32 / max as f32;
    let snapped = (((cur_frac + delta) * 20.0).round() / 20.0).clamp(min_frac, 1.0);
    let direction = if delta > 0.0 { 1 } else { -1 };
    directed_raw(cur, max, snapped, direction, min_frac)
}

impl Backlight {
    /// The first device in `/sys/class/backlight`.
    pub fn detect() -> Result<Backlight, Missing> {
        Self::detect_in(Path::new("/sys/class/backlight"))
    }

    /// The first device, by name, in `class`: a `/sys/class/backlight` or a stand-in in tests.
    pub fn detect_in(class: &Path) -> Result<Backlight, Missing> {
        let mut dirs: Vec<PathBuf> = fs::read_dir(class).map(|it| it.flatten().map(|e| e.path()).collect()).unwrap_or_default();
        dirs.sort();
        let dir = dirs.into_iter().next().ok_or(Missing::NoHardware)?;
        let max = fs::read_to_string(dir.join("max_brightness"))
            .ok()
            .and_then(|m| m.trim().parse().ok())
            .filter(|m| *m > 0)
            .ok_or_else(|| Missing::Error("max_brightness unreadable".into()))?;
        let path = dir.join("brightness");
        let bl_power_path = dir.join("bl_power");
        let file = OpenOptions::new().read(true).write(true).open(&path).ok();
        Ok(Backlight { path, bl_power_path, file, max })
    }

    fn ensure_file(&mut self) -> Option<&mut File> {
        if self.file.is_none() {
            self.file = OpenOptions::new().read(true).write(true).open(&self.path).ok();
        }
        self.file.as_mut()
    }

    fn read_raw(&mut self) -> Option<u32> {
        if let Some(file) = self.ensure_file() {
            let mut buf = [0u8; 32];
            if file.seek(SeekFrom::Start(0)).is_ok() {
                if let Ok(n) = file.read(&mut buf) {
                    if let Some(v) = std::str::from_utf8(&buf[..n]).ok().and_then(|s| s.trim().parse::<u32>().ok()) {
                        return Some(v);
                    }
                }
            }
            self.file = None;
        }
        fs::read_to_string(&self.path).ok()?.trim().parse().ok()
    }

    fn write_raw(&mut self, raw: u32) -> Result<(), String> {
        let text = raw.to_string();
        let is_sysfs = self.path.starts_with("/sys/");
        if let Some(file) = self.ensure_file() {
            if file.seek(SeekFrom::Start(0)).is_ok() && file.write_all(text.as_bytes()).is_ok() {
                if !is_sysfs {
                    let _ = file.set_len(text.len() as u64);
                }
                return Ok(());
            }
            self.file = None;
        }
        fs::write(&self.path, text).map_err(|e| format!("backlight: {e}"))
    }

    /// Returns `true` when sysfs `bl_power` reports the panel is blanked
    /// (non-zero, e.g. `4` during `gizlet-power` screen-off/suspend), so UI
    /// level polling does not poison cached user brightness with `0%`.
    pub fn is_blanked(&self) -> bool {
        fs::read_to_string(&self.bl_power_path)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .is_some_and(|v| v != 0)
    }

    /// The level, 0.0–1.0.
    pub fn get(&mut self) -> Option<f32> {
        self.read_raw().map(|v| v as f32 / self.max as f32)
    }

    /// Sets the level, 0.0–1.0; never fully dark, as a black screen looks like a dead device.
    pub fn set(&mut self, value: f32) -> Result<(), String> {
        let raw = target_raw(value, self.max);
        self.write_raw(raw)
    }

    /// Sets the level toward `value` (0.0–1.0) in `direction` (`> 0` brighter, `< 0` dimmer,
    /// `0` absolute set), ensuring coarse backlights move by at least one hardware tick when
    /// `round()` would otherwise leave `brightness` unchanged. Returns the resulting 0.0–1.0 level.
    pub fn set_toward(&mut self, value: f32, direction: i8) -> Result<f32, String> {
        let cur = self.read_raw().unwrap_or_else(|| target_raw(value, self.max));
        let raw = directed_raw(cur, self.max, value, direction, 0.05);
        self.write_raw(raw)?;
        Ok(raw as f32 / self.max as f32)
    }

    /// Steps the level relative to the current hardware tick by `delta` (`±0.05` or `±0.10`)
    /// with floor `min_fraction`. Guarantees at least `±1` hardware tick on coarse backlights.
    pub fn step(&mut self, delta: f32, min_fraction: f32) -> Result<(), String> {
        let cur = self.read_raw().unwrap_or_else(|| target_raw(0.5, self.max));
        let raw = step_raw(cur, self.max, delta, min_fraction);
        self.write_raw(raw)
    }

    /// The level in whole percent, as the Launcher shows and stores it.
    pub fn percent(&mut self) -> Option<u8> {
        self.get().map(crate::device_levels::quantize_brightness)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn test_class(tag: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let class = std::env::temp_dir().join(format!(
            "gizlet-backlight-{}-{}-{}",
            tag,
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&class);
        class
    }

    #[test]
    fn reads_and_sets_the_first_device_never_fully_dark() {
        let class = test_class("basic");
        assert_eq!(Backlight::detect_in(&class).err(), Some(Missing::NoHardware));
        let dir = class.join("backlight");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("brightness"), "50\n").unwrap();
        assert!(matches!(Backlight::detect_in(&class), Err(Missing::Error(_))), "no max_brightness");
        fs::write(dir.join("max_brightness"), "200\n").unwrap();
        let mut backlight = Backlight::detect_in(&class).unwrap();
        assert_eq!(backlight.get(), Some(0.25));
        backlight.set(0.8).unwrap();
        assert_eq!(fs::read_to_string(dir.join("brightness")).unwrap().trim(), "160");
        assert_eq!(backlight.percent(), Some(80));
        // Plain test files truncate cleanly when shrinking from 3 digits to 2.
        backlight.set(0.0).unwrap();
        assert_eq!(fs::read_to_string(dir.join("brightness")).unwrap().trim(), "10", "a twentieth at least");
        let _ = fs::remove_dir_all(&class);
    }

    #[test]
    fn coarse_12_level_backlight_steps_through_every_level_without_deadlock() {
        // Exact repro of A133 TRIMUI Brick Pro 12-entry DTS (max_brightness = 11, default = 8 -> 73%).
        let class = test_class("coarse-11");
        let dir = class.join("backlight");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("max_brightness"), "11\n").unwrap();
        fs::write(dir.join("brightness"), "8\n").unwrap();

        let mut bl = Backlight::detect_in(&class).unwrap();
        // Stepping up from default level 8 (73%) must pass 9 (82%), 10 (91%), and reach 11 (100%).
        let mut up_levels = vec![bl.read_raw().unwrap()];
        for _ in 0..4 {
            bl.step(0.05, 0.05).unwrap();
            up_levels.push(bl.read_raw().unwrap());
        }
        assert_eq!(up_levels, vec![8, 9, 10, 11, 11]);

        // Stepping down from 11 (100%) must smoothly traverse every level down to 1 (9%) and never turn off.
        let mut down_levels = vec![bl.read_raw().unwrap()];
        for _ in 0..11 {
            bl.step(-0.05, 0.05).unwrap();
            down_levels.push(bl.read_raw().unwrap());
        }
        assert_eq!(down_levels, vec![11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 1]);

        // Stepping back up from 1 (9%) visits every level up to 11 (100%).
        let mut climb = vec![bl.read_raw().unwrap()];
        for _ in 0..10 {
            bl.step(0.05, 0.05).unwrap();
            climb.push(bl.read_raw().unwrap());
        }
        assert_eq!(climb, vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
        let _ = fs::remove_dir_all(&class);
    }

    #[test]
    fn coarse_5_level_and_directed_sysui_steps_never_stall() {
        let class = test_class("coarse-5");
        let dir = class.join("backlight");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("max_brightness"), "5\n").unwrap();
        fs::write(dir.join("brightness"), "4\n").unwrap(); // 80%

        let mut bl = Backlight::detect_in(&class).unwrap();
        // FN menu 10% step down from 80% -> target 70% rounds to 4 (80%); directed step drops to 3 (60%).
        let actual = bl.set_toward(0.70, -1).unwrap();
        assert_eq!(bl.read_raw(), Some(3));
        assert!((actual - 0.60).abs() < 1e-6);

        // Continue stepping down with 10% FN deltas down to 1 (20%), then stay at 1.
        assert_eq!((bl.set_toward(0.50, -1).unwrap() * 100.0).round() as u8, 40);
        assert_eq!((bl.set_toward(0.30, -1).unwrap() * 100.0).round() as u8, 20);
        assert_eq!((bl.set_toward(0.10, -1).unwrap() * 100.0).round() as u8, 20);

        // Step up back to 100%.
        assert_eq!((bl.set_toward(0.30, 1).unwrap() * 100.0).round() as u8, 40);
        assert_eq!((bl.set_toward(0.50, 1).unwrap() * 100.0).round() as u8, 60);
        assert_eq!((bl.set_toward(0.70, 1).unwrap() * 100.0).round() as u8, 80);
        assert_eq!((bl.set_toward(0.90, 1).unwrap() * 100.0).round() as u8, 100);
        assert_eq!((bl.set_toward(1.00, 1).unwrap() * 100.0).round() as u8, 100);
        let _ = fs::remove_dir_all(&class);
    }

    #[test]
    fn fine_255_and_degenerate_1_backlights_behave_cleanly() {
        // 256-level DTS (0..255, default 160 -> 63%): snaps onto the 5% grid like before.
        assert_eq!(step_raw(160, 255, 0.05, 0.05), 179); // 70%
        assert_eq!(step_raw(179, 255, 0.05, 0.05), 191); // 75%
        assert_eq!(step_raw(160, 255, -0.05, 0.05), 153); // 60%
        assert_eq!(step_raw(13, 255, -0.05, 0.05), 13); // 5% floor
        assert_eq!(step_raw(12, 255, -0.05, 0.05), 12); // already below floor: never raised on Left
        assert_eq!(step_raw(255, 255, 0.05, 0.05), 255); // 100% ceiling

        // Every max_brightness from 1..=30 can traverse from floor_raw to max and back without stalling.
        for max in 1..=30u32 {
            let floor_raw = target_raw(0.05, max);
            let mut cur = floor_raw;
            for _ in 0..max {
                if cur == max {
                    break;
                }
                let next = step_raw(cur, max, 0.05, 0.05);
                assert!(next > cur, "upward stall at {cur}/{max} -> {next}");
                cur = next;
            }
            assert_eq!(cur, max, "failed to reach max for max={max}");

            for _ in 0..max {
                if cur == floor_raw {
                    break;
                }
                let next = step_raw(cur, max, -0.05, 0.05);
                assert!(next < cur, "downward stall at {cur}/{max} -> {next}");
                cur = next;
            }
            assert_eq!(cur, floor_raw, "failed to reach floor_raw for max={max}");
        }
    }

    #[test]
    fn is_blanked_reflects_sysfs_bl_power() {
        let class = test_class("bl-power");
        let dir = class.join("backlight");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("max_brightness"), "255\n").unwrap();
        fs::write(dir.join("brightness"), "128\n").unwrap();

        let bl = Backlight::detect_in(&class).unwrap();
        // Missing bl_power means unblanked.
        assert!(!bl.is_blanked());

        fs::write(dir.join("bl_power"), "0\n").unwrap();
        assert!(!bl.is_blanked());

        // FB_BLANK_POWERDOWN (4) means blanked.
        fs::write(dir.join("bl_power"), "4\n").unwrap();
        assert!(bl.is_blanked());

        fs::write(dir.join("bl_power"), "0\n").unwrap();
        assert!(!bl.is_blanked());
        let _ = fs::remove_dir_all(&class);
    }
}
