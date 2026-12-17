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
    file: Option<File>,
    max: u32,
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
        let file = OpenOptions::new().read(true).write(true).open(&path).ok();
        Ok(Backlight { path, file, max })
    }

    fn ensure_file(&mut self) -> Option<&mut File> {
        if self.file.is_none() {
            self.file = OpenOptions::new().read(true).write(true).open(&self.path).ok();
        }
        self.file.as_mut()
    }

    /// The level, 0.0–1.0.
    pub fn get(&mut self) -> Option<f32> {
        if let Some(file) = self.ensure_file() {
            let mut buf = [0u8; 32];
            if file.seek(SeekFrom::Start(0)).is_ok() {
                if let Ok(n) = file.read(&mut buf) {
                    if let Some(v) = std::str::from_utf8(&buf[..n]).ok().and_then(|s| s.trim().parse::<u32>().ok()) {
                        return Some(v as f32 / self.max as f32);
                    }
                }
            }
            self.file = None;
        }
        let v: u32 = fs::read_to_string(&self.path).ok()?.trim().parse().ok()?;
        Some(v as f32 / self.max as f32)
    }

    /// Sets the level, 0.0–1.0; never fully dark, as a black screen looks like a dead device.
    pub fn set(&mut self, value: f32) -> Result<(), String> {
        let raw = ((value * self.max as f32).round() as u32).clamp((self.max / 20).max(1), self.max);
        let text = raw.to_string();
        if let Some(file) = self.ensure_file() {
            if file.seek(SeekFrom::Start(0)).is_ok() && file.write_all(text.as_bytes()).is_ok() {
                return Ok(());
            }
            self.file = None;
        }
        fs::write(&self.path, text).map_err(|e| format!("backlight: {e}"))
    }

    /// The level in whole percent, as the Launcher shows and stores it.
    pub fn percent(&mut self) -> Option<u8> {
        self.get().map(crate::device_levels::quantize_brightness)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_sets_the_first_device_never_fully_dark() {
        let class = std::env::temp_dir().join(format!("gizlet-backlight-{}", std::process::id()));
        let _ = fs::remove_dir_all(&class);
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
        // sysfs takes each write whole; a plain file needs emptying first.
        fs::write(dir.join("brightness"), "").unwrap();
        backlight.set(0.0).unwrap();
        assert_eq!(fs::read_to_string(dir.join("brightness")).unwrap().trim(), "10", "a twentieth at least");
        let _ = fs::remove_dir_all(&class);
    }
}
