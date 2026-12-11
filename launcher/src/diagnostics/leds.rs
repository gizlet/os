//! LED enumeration and reversible test control backed by `/sys/class/leds/*`.
//!
//! Captures the original `trigger` and `brightness` of every modified LED so
//! `restore_all` and `Drop` return the hardware indicators to their prior state
//! (e.g. `heartbeat` / battery charging triggers).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::{read_optional_trimmed, read_trimmed, write_sysfs};

/// Default Linux LED sysfs class directory.
pub const LEDS_CLASS_PATH: &str = "/sys/class/leds";

/// Snapshot of a single LED's state from `/sys/class/leds/<name>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedInfo {
    /// Sysfs directory name (e.g. `blue:status`, `red:charging`, `green:gamepad`).
    pub name: String,
    /// Full path to `/sys/class/leds/<name>`.
    pub path: PathBuf,
    /// Current brightness value.
    pub brightness: u32,
    /// Maximum supported brightness (`max_brightness`, defaults to `1` if missing).
    pub max_brightness: u32,
    /// Currently active trigger (token wrapped in `[...]` inside `trigger`).
    pub active_trigger: Option<String>,
    /// All triggers listed in `/sys/class/leds/<name>/trigger`.
    pub available_triggers: Vec<String>,
    /// Whether this entry has a writable `trigger` file.
    pub has_trigger: bool,
}

/// Original state saved prior to modifying an LED during testing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedSnapshot {
    pub name: String,
    pub path: PathBuf,
    pub initial_trigger: Option<String>,
    pub initial_brightness: u32,
}

/// Parses a sysfs `trigger` file (e.g. `"none timer [heartbeat] default-on"`).
///
/// Returns `(active_trigger, available_triggers)` with brackets stripped.
pub fn parse_trigger_list(raw: &str) -> (Option<String>, Vec<String>) {
    let mut active = None;
    let mut available = Vec::new();
    for tok in raw.split_whitespace() {
        if let Some(inner) = tok.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            if !inner.is_empty() {
                active = Some(inner.to_string());
                available.push(inner.to_string());
            }
        } else {
            available.push(tok.to_string());
        }
    }
    (active, available)
}

/// Enumerates all LEDs under `/sys/class/leds`, sorted by name.
pub fn list_leds() -> io::Result<Vec<LedInfo>> {
    list_leds_from(Path::new(LEDS_CLASS_PATH))
}

/// Enumerates all LEDs under a caller-supplied root directory (test-friendly).
pub fn list_leds_from(root: &Path) -> io::Result<Vec<LedInfo>> {
    let entries = match fs::read_dir(root) {
        Ok(e) => e,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };

    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            dirs.push((entry.file_name().to_string_lossy().into_owned(), path));
        }
    }
    dirs.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out = Vec::with_capacity(dirs.len());
    for (name, path) in dirs {
        let brightness = read_optional_trimmed(&path.join("brightness"))
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let max_brightness = read_optional_trimmed(&path.join("max_brightness"))
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(1)
            .max(1);
        let (active_trigger, available_triggers, has_trigger) =
            match read_trimmed(&path.join("trigger")) {
                Ok(raw) => {
                    let (active, avail) = parse_trigger_list(&raw);
                    (active, avail, true)
                }
                Err(_) => (None, Vec::new(), false),
            };
        out.push(LedInfo {
            name,
            path,
            brightness,
            max_brightness,
            active_trigger,
            available_triggers,
            has_trigger,
        });
    }
    Ok(out)
}

/// Reversible LED controller for interactive hardware diagnostics.
///
/// The first modification to any LED snapshots its original `trigger` and
/// `brightness`; subsequent edits keep that original snapshot intact until
/// [`LedController::restore_led`] or [`LedController::restore_all`] (or `Drop`)
/// puts hardware back as found.
#[derive(Debug)]
pub struct LedController {
    root: PathBuf,
    snapshots: BTreeMap<String, LedSnapshot>,
}

impl Default for LedController {
    fn default() -> Self {
        Self::new()
    }
}

impl LedController {
    /// Creates a controller targeting `/sys/class/leds`.
    pub fn new() -> Self {
        Self::with_root(PathBuf::from(LEDS_CLASS_PATH))
    }

    /// Creates a controller targeting a custom sysfs directory (e.g. mock test tree).
    pub fn with_root(root: PathBuf) -> Self {
        Self {
            root,
            snapshots: BTreeMap::new(),
        }
    }

    /// Reads current metadata for all enumerated LEDs.
    pub fn list(&self) -> io::Result<Vec<LedInfo>> {
        list_leds_from(&self.root)
    }

    /// Reads current metadata for one named LED.
    pub fn inspect(&self, name: &str) -> io::Result<Option<LedInfo>> {
        Ok(self.list()?.into_iter().find(|led| led.name == name))
    }

    /// Number of LEDs currently holding unsaved diagnostic overrides.
    pub fn modified_count(&self) -> usize {
        self.snapshots.len()
    }

    /// Returns a snapshot recorded for `name`, if modified in this session.
    pub fn snapshot_for(&self, name: &str) -> Option<&LedSnapshot> {
        self.snapshots.get(name)
    }

    /// Switches `name` to manual mode (`trigger = "none"`) and full brightness.
    pub fn test_on(&mut self, name: &str) -> io::Result<()> {
        let info = self.require_led(name)?;
        self.apply_manual(&info, info.max_brightness)
    }

    /// Switches `name` to manual mode (`trigger = "none"`) and brightness `0`.
    pub fn test_off(&mut self, name: &str) -> io::Result<()> {
        let info = self.require_led(name)?;
        self.apply_manual(&info, 0)
    }

    /// Sets `name` to manual mode and an explicit brightness value (clamped to `max_brightness`).
    pub fn set_brightness(&mut self, name: &str, brightness: u32) -> io::Result<()> {
        let info = self.require_led(name)?;
        let clamped = brightness.min(info.max_brightness);
        self.apply_manual(&info, clamped)
    }

    /// Drives every enumerated LED either full-on (`on == true`) or full-off (`on == false`).
    pub fn set_all_test(&mut self, on: bool) -> io::Result<()> {
        let leds = self.list()?;
        let mut first_err = None;
        for led in leds {
            let target = if on { led.max_brightness } else { 0 };
            if let Err(err) = self.apply_manual(&led, target) {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Restores a single LED to its pre-test trigger and brightness.
    pub fn restore_led(&mut self, name: &str) -> io::Result<()> {
        let Some(snap) = self.snapshots.remove(name) else {
            return Ok(());
        };
        restore_snapshot(&snap)
    }

    /// Restores every modified LED to its original trigger and brightness.
    ///
    /// Continues restoring remaining LEDs if one fails, returning the first error.
    pub fn restore_all(&mut self) -> io::Result<()> {
        let pending: Vec<LedSnapshot> = std::mem::take(&mut self.snapshots).into_values().collect();
        let mut first_err = None;
        for snap in pending {
            if let Err(err) = restore_snapshot(&snap) {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn require_led(&self, name: &str) -> io::Result<LedInfo> {
        self.inspect(name)?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("LED '{name}' not found"))
        })
    }

    fn apply_manual(&mut self, info: &LedInfo, brightness: u32) -> io::Result<()> {
        // Capture initial trigger/brightness only on the first mutation so multi-step tests
        // never lose the hardware's true baseline state.
        self.snapshots
            .entry(info.name.clone())
            .or_insert_with(|| LedSnapshot {
                name: info.name.clone(),
                path: info.path.clone(),
                initial_trigger: info.active_trigger.clone(),
                initial_brightness: info.brightness,
            });

        if info.has_trigger && info.available_triggers.iter().any(|t| t == "none") {
            write_sysfs(&info.path.join("trigger"), "none")?;
        }
        write_sysfs(&info.path.join("brightness"), &brightness.to_string())
    }
}

impl Drop for LedController {
    fn drop(&mut self) {
        let _ = self.restore_all();
    }
}

fn restore_snapshot(snap: &LedSnapshot) -> io::Result<()> {
    restore_snapshot_with(snap, write_sysfs)
}

fn restore_snapshot_with<W>(snap: &LedSnapshot, mut write: W) -> io::Result<()>
where
    W: FnMut(&Path, &str) -> io::Result<()>,
{
    // Restore brightness BEFORE trigger: Linux led-class.c's brightness store
    // cancels any active trigger back to `none`. Writing a saved `0` brightness
    // after restoring `heartbeat` or `battery-charging` would leave the LED stuck
    // in manual mode with brightness 0.
    write(
        &snap.path.join("brightness"),
        &snap.initial_brightness.to_string(),
    )?;
    if let Some(trigger) = &snap.initial_trigger {
        write(&snap.path.join("trigger"), trigger)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_mock_led(
        root: &Path,
        name: &str,
        brightness: u32,
        max_brightness: u32,
        trigger: &str,
    ) {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("brightness"), format!("{brightness}\n")).unwrap();
        fs::write(dir.join("max_brightness"), format!("{max_brightness}\n")).unwrap();
        fs::write(dir.join("trigger"), format!("{trigger}\n")).unwrap();
    }

    #[test]
    fn parses_trigger_list_and_active_marker() {
        let (active, avail) = parse_trigger_list("none mmc0 timer [heartbeat] default-on");
        assert_eq!(active.as_deref(), Some("heartbeat"));
        assert_eq!(
            avail,
            vec!["none", "mmc0", "timer", "heartbeat", "default-on"]
        );

        let (active2, avail2) = parse_trigger_list("[none] usb-gadget");
        assert_eq!(active2.as_deref(), Some("none"));
        assert_eq!(avail2, vec!["none", "usb-gadget"]);
    }

    #[test]
    fn enumerates_tests_and_restores_all_leds() {
        let root = std::env::temp_dir().join(format!("gizlet-led-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        create_mock_led(
            &root,
            "blue:status",
            0,
            255,
            "none timer [heartbeat] default-on",
        );
        create_mock_led(&root, "red:charging", 1, 1, "none [battery-charging]");
        create_mock_led(&root, "green:gamepad", 0, 255, "[none] default-on");

        {
            let mut ctrl = LedController::with_root(root.clone());
            let leds = ctrl.list().unwrap();
            assert_eq!(leds.len(), 3);
            assert_eq!(leds[0].name, "blue:status");
            assert_eq!(leds[0].active_trigger.as_deref(), Some("heartbeat"));
            assert_eq!(leds[2].name, "red:charging");

            ctrl.test_on("blue:status").unwrap();
            assert_eq!(
                read_trimmed(&root.join("blue:status/trigger")).unwrap(),
                "none"
            );
            assert_eq!(
                read_trimmed(&root.join("blue:status/brightness")).unwrap(),
                "255"
            );

            // Second toggle must not overwrite the saved `heartbeat` / `0` snapshot.
            ctrl.test_off("blue:status").unwrap();
            assert_eq!(
                read_trimmed(&root.join("blue:status/brightness")).unwrap(),
                "0"
            );
            let snap = ctrl.snapshot_for("blue:status").unwrap();
            assert_eq!(snap.initial_trigger.as_deref(), Some("heartbeat"));
            assert_eq!(snap.initial_brightness, 0);

            ctrl.set_all_test(true).unwrap();
            assert_eq!(
                read_trimmed(&root.join("red:charging/brightness")).unwrap(),
                "1"
            );
            assert_eq!(
                read_trimmed(&root.join("green:gamepad/brightness")).unwrap(),
                "255"
            );
            assert_eq!(ctrl.modified_count(), 3);
        }

        // Dropping LedController must restore initial triggers and brightnesses.
        assert_eq!(
            read_trimmed(&root.join("blue:status/trigger")).unwrap(),
            "heartbeat"
        );
        assert_eq!(
            read_trimmed(&root.join("blue:status/brightness")).unwrap(),
            "0"
        );
        assert_eq!(
            read_trimmed(&root.join("red:charging/trigger")).unwrap(),
            "battery-charging"
        );
        assert_eq!(
            read_trimmed(&root.join("red:charging/brightness")).unwrap(),
            "1"
        );
        assert_eq!(
            read_trimmed(&root.join("green:gamepad/trigger")).unwrap(),
            "none"
        );
        assert_eq!(
            read_trimmed(&root.join("green:gamepad/brightness")).unwrap(),
            "0"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn restore_writes_brightness_before_trigger_so_zero_brightness_keeps_trigger() {
        let led_dir = PathBuf::from("/mock/sys/class/leds/red:charging");
        let snap = LedSnapshot {
            name: "red:charging".into(),
            path: led_dir.clone(),
            initial_trigger: Some("battery-charging".into()),
            initial_brightness: 0,
        };

        // Simulate Linux led-class.c: writing `brightness` removes any active trigger (`none`),
        // whereas writing `trigger` afterwards activates that trigger cleanly.
        let mut active_trigger = String::from("none");
        let mut brightness = String::from("1");
        let mut write_order = Vec::new();

        restore_snapshot_with(&snap, |path, val| {
            let attr = path.file_name().unwrap().to_string_lossy().into_owned();
            write_order.push((attr.clone(), val.to_string()));
            match attr.as_str() {
                "brightness" => {
                    brightness = val.to_string();
                    active_trigger = "none".into();
                }
                "trigger" => {
                    active_trigger = val.to_string();
                }
                _ => unreachable!("unexpected sysfs attribute: {attr}"),
            }
            Ok(())
        })
        .unwrap();

        assert_eq!(
            write_order,
            vec![
                ("brightness".to_string(), "0".to_string()),
                ("trigger".to_string(), "battery-charging".to_string()),
            ]
        );
        assert_eq!(brightness, "0");
        assert_eq!(active_trigger, "battery-charging");
    }
}
