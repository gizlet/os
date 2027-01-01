//! Joystick RGB LED ring controller for Anbernic H700 handhelds
//! (RG40XX H, RG40XX V, RG CubeXX).
//!
//! Hardware architecture:
//! - The built-in `leds-anbernic-h700` kernel serdev driver owns UART5
//!   (`0x05001400`, 115200 8N1) and the CH32V003 power-enable GPIO (`PI7`),
//!   exposing standard Linux multicolor LED class devices:
//!   - Dual-ring boards (RG40XX H, RG CubeXX):
//!     `/sys/class/leds/rgb:gamepad-left` and `/sys/class/leds/rgb:gamepad-right`
//!   - Single-ring boards (RG40XX V):
//!     `/sys/class/leds/rgb:gamepad`
//! - Non-root apps and `gizlet-device-input` (`LedBank`) drive `brightness` and
//!   `multi_intensity` directly (granted to the `input` group by
//!   `90-gizlet-gamepad-leds.rules`).
//! - Autonomous zero-CPU MCU effects (`solid`, `breathing`, `cycle`, `rainbow`)
//!   are exposed on the serdev device (`<led>/device/effect` and
//!   `<led>/device/effect_speed`, root-only) and managed here by
//!   `gizlet-system-ui`.
//!
//! Devices without `/sys/class/leds/*:gamepad*` backed by `device/effect`
//! detect as unavailable and hide the H700 autonomous RGB effect settings.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

pub const MIN_BRIGHTNESS: u8 = 10;
pub const MAX_BRIGHTNESS: u8 = 100;
pub const DEFAULT_BRIGHTNESS: u8 = 60;
pub const DEFAULT_EFFECT_SPEED: u8 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RgbLedMode {
    Off,
    Solid,
    Breathing,
    Rainbow,
    Cycle,
}

impl RgbLedMode {
    pub const ALL: [Self; 5] = [
        Self::Off,
        Self::Solid,
        Self::Breathing,
        Self::Rainbow,
        Self::Cycle,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Solid => "solid",
            Self::Breathing => "breathing",
            Self::Rainbow => "rainbow",
            Self::Cycle => "cycle",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        Self::ALL.into_iter().find(|m| m.key() == s)
    }

    pub fn cycle(self, step: i32) -> Self {
        let n = Self::ALL.len() as i32;
        let idx = Self::ALL.iter().position(|&m| m == self).unwrap_or(0) as i32;
        Self::ALL[(idx + step).rem_euclid(n) as usize]
    }

    pub fn is_lit(self) -> bool {
        self != Self::Off
    }

    pub fn uses_color(self) -> bool {
        matches!(self, Self::Solid | Self::Breathing)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RgbLedColor {
    Cyan,
    White,
    Blue,
    Purple,
    Pink,
    Red,
    Orange,
    Yellow,
    Green,
}

impl RgbLedColor {
    pub const ALL: [Self; 9] = [
        Self::Cyan,
        Self::White,
        Self::Blue,
        Self::Purple,
        Self::Pink,
        Self::Red,
        Self::Orange,
        Self::Yellow,
        Self::Green,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Cyan => "cyan",
            Self::White => "white",
            Self::Blue => "blue",
            Self::Purple => "purple",
            Self::Pink => "pink",
            Self::Red => "red",
            Self::Orange => "orange",
            Self::Yellow => "yellow",
            Self::Green => "green",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        Self::ALL.into_iter().find(|c| c.key() == s)
    }

    pub fn cycle(self, step: i32) -> Self {
        let n = Self::ALL.len() as i32;
        let idx = Self::ALL.iter().position(|&c| c == self).unwrap_or(0) as i32;
        Self::ALL[(idx + step).rem_euclid(n) as usize]
    }

    pub fn rgb(self) -> [u8; 3] {
        match self {
            Self::Cyan => [0, 216, 255],
            Self::White => [255, 255, 255],
            Self::Blue => [40, 104, 255],
            Self::Purple => [168, 56, 255],
            Self::Pink => [255, 40, 150],
            Self::Red => [255, 36, 36],
            Self::Orange => [255, 120, 16],
            Self::Yellow => [255, 208, 24],
            Self::Green => [24, 232, 88],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RgbLedConfig {
    pub mode: RgbLedMode,
    pub color: RgbLedColor,
    /// Brightness percentage clamped to `MIN_BRIGHTNESS..=MAX_BRIGHTNESS` (10..=100).
    pub brightness: u8,
}

impl Default for RgbLedConfig {
    fn default() -> Self {
        Self {
            mode: RgbLedMode::Rainbow,
            color: RgbLedColor::Cyan,
            brightness: DEFAULT_BRIGHTNESS,
        }
    }
}

impl RgbLedConfig {
    /// Device-wide preference file under `<prefix>/device/settings/rgb-leds.ini`.
    pub fn path() -> PathBuf {
        gizlet_base::paths::prefix().join("device/settings/rgb-leds.ini")
    }

    pub fn parse(text: &str) -> Self {
        let mut cfg = Self::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "mode" => {
                    if let Some(m) = RgbLedMode::parse(v) {
                        cfg.mode = m;
                    }
                }
                "color" => {
                    if let Some(c) = RgbLedColor::parse(v) {
                        cfg.color = c;
                    }
                }
                "brightness" => {
                    if let Ok(pct) = v.parse::<u16>() {
                        cfg.brightness = (pct as u8).clamp(MIN_BRIGHTNESS, MAX_BRIGHTNESS);
                    }
                }
                _ => {}
            }
        }
        cfg
    }

    pub fn render(&self) -> String {
        format!(
            "mode = {}\ncolor = {}\nbrightness = {}\n",
            self.mode.key(),
            self.color.key(),
            self.brightness.clamp(MIN_BRIGHTNESS, MAX_BRIGHTNESS),
        )
    }

    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path).map(|t| Self::parse(&t)).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        gizlet_base::write_atomic(path, self.render().as_bytes())
    }

    /// Encodes as `"<mode> <color> <brightness>"` for `ControlLine::RgbLeds`.
    pub fn to_control_args(self) -> String {
        format!(
            "{} {} {}",
            self.mode.key(),
            self.color.key(),
            self.brightness.clamp(MIN_BRIGHTNESS, MAX_BRIGHTNESS),
        )
    }

    pub fn parse_control_args(s: &str) -> Option<Self> {
        let mut parts = s.split_whitespace();
        let mode = RgbLedMode::parse(parts.next()?)?;
        let color = RgbLedColor::parse(parts.next()?)?;
        let raw_bri: u16 = parts.next()?.parse().ok()?;
        if parts.next().is_some() || raw_bri > u16::from(MAX_BRIGHTNESS) {
            return None;
        }
        let brightness = (raw_bri as u8).clamp(MIN_BRIGHTNESS, MAX_BRIGHTNESS);
        Some(Self { mode, color, brightness })
    }

    pub fn brightness_fraction(self) -> f32 {
        f32::from(self.brightness.clamp(MIN_BRIGHTNESS, MAX_BRIGHTNESS)) / 100.0
    }

    /// Quantizes a 0.0..=1.0 slider value onto a 5% grid clamped to `10..=100`.
    /// Returns true if the stored percentage changed.
    pub fn set_brightness_fraction(&mut self, value: f32) -> bool {
        let pct = if value.is_finite() {
            (((value.clamp(0.0, 1.0) * 20.0).round() as i32) * 5)
                .clamp(i32::from(MIN_BRIGHTNESS), i32::from(MAX_BRIGHTNESS)) as u8
        } else {
            DEFAULT_BRIGHTNESS
        };
        let changed = self.brightness != pct;
        self.brightness = pct;
        changed
    }

    /// Scales percentage `10..=100` to LED brightness byte `26..=255`.
    pub fn hw_brightness(self) -> u8 {
        let pct = u16::from(self.brightness.clamp(MIN_BRIGHTNESS, MAX_BRIGHTNESS));
        ((pct * 255 + 50) / 100).clamp(1, 255) as u8
    }
}

/// Sysfs files for one multicolor gamepad LED zone (e.g. `rgb:gamepad-left`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedZonePaths {
    pub brightness: PathBuf,
    pub multi_intensity: PathBuf,
}

/// Discovered `leds-anbernic-h700` sysfs interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hardware {
    pub zones: Vec<LedZonePaths>,
    pub effect_path: PathBuf,
    pub effect_speed_path: Option<PathBuf>,
}

fn is_gamepad_led_name(name: &str) -> bool {
    let Some((_, func)) = name.split_once(':') else {
        return false;
    };
    func == "gamepad" || func.starts_with("gamepad-")
}

/// Discovers `leds-anbernic-h700` multicolor gamepad LEDs and their serdev
/// `effect` attribute under `leds_dir` (`/sys/class/leds`).
///
/// Other boards that expose `/sys/class/leds/*:gamepad*` without an autonomous
/// MCU effect controller (such as A133 `leds-sun50i-a100` or RK3326 GPIO LEDs)
/// lack `device/effect` and cleanly return `None`.
pub fn detect_in(leds_dir: &Path) -> Option<Hardware> {
    let mut names: Vec<String> = fs::read_dir(leds_dir)
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| is_gamepad_led_name(name))
        .collect();
    names.sort();

    let mut zones = Vec::new();
    let mut effect_path: Option<PathBuf> = None;
    let mut effect_speed_path: Option<PathBuf> = None;

    for name in names {
        let dir = leds_dir.join(&name);
        let brightness = dir.join("brightness");
        let multi_intensity = dir.join("multi_intensity");
        let effect = dir.join("device/effect");
        if !brightness.is_file() || !multi_intensity.is_file() || !effect.is_file() {
            continue;
        }
        if effect_path.is_none() {
            let speed = dir.join("device/effect_speed");
            effect_speed_path = speed.is_file().then_some(speed);
            effect_path = Some(effect);
        }
        zones.push(LedZonePaths { brightness, multi_intensity });
    }

    Some(Hardware {
        zones,
        effect_path: effect_path?,
        effect_speed_path,
    })
}

/// Applies `cfg` through the kernel multicolor LED + `effect` sysfs contract.
///
/// Writing `multi_intensity` + `brightness` on each zone followed immediately
/// by `device/effect` coalesces inside the kernel driver's 2 ms workqueue into
/// a single UART5 frame without intermediate solid flashes.
pub fn apply_to(hw: &Hardware, cfg: RgbLedConfig) -> io::Result<()> {
    if !cfg.mode.is_lit() {
        // Keep subled intensities non-zero (white) when turning off so plain
        // brightness-only callers (such as Page::Diagnostics) can still toggle
        // a ring on even right after ButtonTest::clear_leds().
        for zone in &hw.zones {
            fs::write(&zone.multi_intensity, b"255 255 255\n")?;
            fs::write(&zone.brightness, b"0\n")?;
        }
        return Ok(());
    }

    let bri = cfg.hw_brightness();
    let bri_text = format!("{bri}\n");
    let rgb = if cfg.mode.uses_color() { cfg.color.rgb() } else { [255, 255, 255] };
    let intensity_text = format!("{} {} {}\n", rgb[0], rgb[1], rgb[2]);

    for zone in &hw.zones {
        fs::write(&zone.multi_intensity, intensity_text.as_bytes())?;
        fs::write(&zone.brightness, bri_text.as_bytes())?;
    }

    if matches!(cfg.mode, RgbLedMode::Cycle | RgbLedMode::Rainbow) {
        if let Some(speed_path) = hw.effect_speed_path.as_ref() {
            fs::write(speed_path, format!("{DEFAULT_EFFECT_SPEED}\n"))?;
        }
    }
    fs::write(&hw.effect_path, format!("{}\n", cfg.mode.key()))?;
    Ok(())
}

/// Turns off all zones (causing the kernel driver to send an off frame and cut
/// PI7 power) while preserving existing channel intensities.
pub fn power_off_hw(hw: &Hardware) -> io::Result<()> {
    for zone in &hw.zones {
        fs::write(&zone.brightness, b"0\n")?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn detect() -> Option<Hardware> {
    detect_in(Path::new("/sys/class/leds"))
}

#[cfg(not(target_os = "linux"))]
pub fn detect() -> Option<Hardware> {
    None
}

pub fn is_available() -> bool {
    detect().is_some()
}

impl Hardware {
    pub fn apply(&self, cfg: RgbLedConfig) -> io::Result<()> {
        apply_to(self, cfg)
    }

    pub fn power_off(&self) -> io::Result<()> {
        power_off_hw(self)
    }
}

pub trait RgbBackend: Send + 'static {
    fn apply(&self, cfg: RgbLedConfig) -> io::Result<()>;
    fn power_off(&self) -> io::Result<()>;
}

impl RgbBackend for Hardware {
    fn apply(&self, cfg: RgbLedConfig) -> io::Result<()> {
        Hardware::apply(self, cfg)
    }

    fn power_off(&self) -> io::Result<()> {
        Hardware::power_off(self)
    }
}

struct WorkerState {
    desired: RgbLedConfig,
    seq: u64,
    screen_off: bool,
    stop: bool,
}

enum WorkerAction {
    Apply(RgbLedConfig),
    PowerOff,
}

/// Coalescing background worker that writes sysfs LED updates without blocking
/// the system UI event loop.
pub struct RgbLedWorker {
    shared: Arc<(Mutex<WorkerState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl RgbLedWorker {
    /// Spawns the worker when H700 RGB LED hardware is present, applying
    /// `initial` immediately unless `screen_off` is already true.
    pub fn spawn(initial: RgbLedConfig, screen_off: bool) -> Option<Self> {
        let hw = detect()?;
        Self::spawn_with_backend(hw, initial, screen_off)
    }

    fn spawn_with_backend<B: RgbBackend>(backend: B, initial: RgbLedConfig, screen_off: bool) -> Option<Self> {
        let shared = Arc::new((
            Mutex::new(WorkerState {
                desired: initial,
                // When starting while the screen is already off, keep seq at 0
                // so the worker stays idle until on_screen_on() wakes it.
                seq: if screen_off { 0 } else { 1 },
                screen_off,
                stop: false,
            }),
            Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("gizlet-rgb-leds".into())
            .spawn(move || run_worker(backend, worker_shared))
            .ok()?;
        Some(Self { shared, handle: Some(handle) })
    }

    /// Queues a new LED configuration (coalescing rapid slider adjustments).
    /// While the screen is off, the config is recorded for the next wake
    /// without re-lighting the rings.
    pub fn apply(&self, cfg: RgbLedConfig) {
        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.desired = cfg;
        if !guard.screen_off {
            guard.seq = guard.seq.wrapping_add(1);
            cv.notify_one();
        }
    }

    /// Marks the screen off / suspending and schedules a worker power-down so
    /// the rings are still turned off even if a lit apply was already in flight.
    pub fn on_screen_off(&self) {
        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.screen_off = true;
        guard.seq = guard.seq.wrapping_add(1);
        cv.notify_one();
    }

    /// Marks the screen awake and forces a full re-apply of `cfg`.
    pub fn on_screen_on(&self, cfg: RgbLedConfig) {
        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.screen_off = false;
        guard.desired = cfg;
        guard.seq = guard.seq.wrapping_add(1);
        cv.notify_one();
    }

    /// Turns off the RGB rings and joins the worker thread.
    pub fn shutdown(&mut self) {
        let (lock, cv) = &*self.shared;
        {
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.stop = true;
            cv.notify_one();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for RgbLedWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_worker<B: RgbBackend>(backend: B, shared: Arc<(Mutex<WorkerState>, Condvar)>) {
    let mut applied_seq = 0u64;
    loop {
        let action = {
            let (lock, cv) = &*shared;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !guard.stop && guard.seq == applied_seq {
                guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            if guard.stop {
                break;
            }
            applied_seq = guard.seq;
            if guard.screen_off {
                WorkerAction::PowerOff
            } else {
                WorkerAction::Apply(guard.desired)
            }
        };
        match action {
            WorkerAction::Apply(cfg) => {
                if let Err(err) = backend.apply(cfg) {
                    eprintln!("rgb leds: apply failed: {err}");
                }
            }
            WorkerAction::PowerOff => {
                let _ = backend.power_off();
            }
        }
    }
    let _ = backend.power_off();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn unique_temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "gizlet-rgb-leds-test-{}-{}-{id}",
            std::process::id(),
            label
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn create_mock_led(root: &Path, name: &str, with_effect: bool) {
        let led = root.join(name);
        fs::create_dir_all(&led).unwrap();
        fs::write(led.join("brightness"), b"0\n").unwrap();
        fs::write(led.join("multi_intensity"), b"255 255 255\n").unwrap();
        if with_effect {
            let dev = led.join("device");
            fs::create_dir_all(&dev).unwrap();
            fs::write(dev.join("effect"), b"solid\n").unwrap();
            fs::write(dev.join("effect_speed"), b"64\n").unwrap();
        }
    }

    #[test]
    fn detect_finds_dual_and_single_h700_zones_and_ignores_plain_gamepad_leds() {
        let dir = unique_temp_dir("detect");
        // Non-H700 multicolor gamepad LED (e.g. A133 leds-sun50i-a100) has no device/effect.
        create_mock_led(&dir, "rgb:gamepad-0", false);
        // System LEDs must never be picked even if they somehow had attributes.
        create_mock_led(&dir, "red:status", true);
        assert_eq!(detect_in(&dir), None);

        // Dual-zone H700 (RG40XX H / RG CubeXX).
        create_mock_led(&dir, "rgb:gamepad-left", true);
        create_mock_led(&dir, "rgb:gamepad-right", true);
        let hw = detect_in(&dir).expect("should detect H700 dual zones");
        assert_eq!(hw.zones.len(), 2);
        assert!(hw.zones[0].brightness.ends_with("rgb:gamepad-left/brightness"));
        assert!(hw.zones[1].brightness.ends_with("rgb:gamepad-right/brightness"));
        assert!(hw.effect_path.ends_with("rgb:gamepad-left/device/effect"));
        assert!(hw.effect_speed_path.as_ref().unwrap().ends_with("rgb:gamepad-left/device/effect_speed"));

        // Single-zone H700 (RG40XX V).
        let single_dir = unique_temp_dir("detect-single");
        create_mock_led(&single_dir, "rgb:gamepad", true);
        let single_hw = detect_in(&single_dir).expect("should detect RG40XX V single zone");
        assert_eq!(single_hw.zones.len(), 1);
        assert!(single_hw.zones[0].brightness.ends_with("rgb:gamepad/brightness"));

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&single_dir);
    }

    #[test]
    fn apply_writes_standard_multicolor_sysfs_and_effect_for_all_modes() {
        let dir = unique_temp_dir("apply");
        create_mock_led(&dir, "rgb:gamepad-left", true);
        create_mock_led(&dir, "rgb:gamepad-right", true);
        let hw = detect_in(&dir).unwrap();

        // Solid cyan @ 100%
        apply_to(
            &hw,
            RgbLedConfig { mode: RgbLedMode::Solid, color: RgbLedColor::Cyan, brightness: 100 },
        )
        .unwrap();
        for zone in &hw.zones {
            assert_eq!(fs::read_to_string(&zone.multi_intensity).unwrap(), "0 216 255\n");
            assert_eq!(fs::read_to_string(&zone.brightness).unwrap(), "255\n");
        }
        assert_eq!(fs::read_to_string(&hw.effect_path).unwrap(), "solid\n");

        // Breathing red @ 50% -> hw_brightness = 128
        apply_to(
            &hw,
            RgbLedConfig { mode: RgbLedMode::Breathing, color: RgbLedColor::Red, brightness: 50 },
        )
        .unwrap();
        for zone in &hw.zones {
            assert_eq!(fs::read_to_string(&zone.multi_intensity).unwrap(), "255 36 36\n");
            assert_eq!(fs::read_to_string(&zone.brightness).unwrap(), "128\n");
        }
        assert_eq!(fs::read_to_string(&hw.effect_path).unwrap(), "breathing\n");

        // Rainbow @ 60% -> hw_brightness = 153, white intensity + effect=rainbow + speed=64
        apply_to(
            &hw,
            RgbLedConfig { mode: RgbLedMode::Rainbow, color: RgbLedColor::Cyan, brightness: 60 },
        )
        .unwrap();
        for zone in &hw.zones {
            assert_eq!(fs::read_to_string(&zone.multi_intensity).unwrap(), "255 255 255\n");
            assert_eq!(fs::read_to_string(&zone.brightness).unwrap(), "153\n");
        }
        assert_eq!(fs::read_to_string(&hw.effect_path).unwrap(), "rainbow\n");
        assert_eq!(fs::read_to_string(hw.effect_speed_path.as_ref().unwrap()).unwrap(), "64\n");

        // Off clears brightness to 0 while keeping white intensity for Diagnostics toggles
        apply_to(
            &hw,
            RgbLedConfig { mode: RgbLedMode::Off, color: RgbLedColor::Pink, brightness: 80 },
        )
        .unwrap();
        for zone in &hw.zones {
            assert_eq!(fs::read_to_string(&zone.multi_intensity).unwrap(), "255 255 255\n");
            assert_eq!(fs::read_to_string(&zone.brightness).unwrap(), "0\n");
        }

        // power_off_hw zeroes brightness on every zone
        apply_to(
            &hw,
            RgbLedConfig { mode: RgbLedMode::Cycle, color: RgbLedColor::Green, brightness: 40 },
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&hw.effect_path).unwrap(), "cycle\n");
        power_off_hw(&hw).unwrap();
        for zone in &hw.zones {
            assert_eq!(fs::read_to_string(&zone.brightness).unwrap(), "0\n");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_round_trips_ini_and_control_wire_format() {
        let cfg = RgbLedConfig {
            mode: RgbLedMode::Breathing,
            color: RgbLedColor::Purple,
            brightness: 75,
        };
        assert_eq!(RgbLedConfig::parse(&cfg.render()), cfg);
        assert_eq!(RgbLedConfig::parse_control_args(&cfg.to_control_args()), Some(cfg));

        // Out-of-range brightness and unknown keys fall back cleanly.
        let clamped = RgbLedConfig::parse("mode = solid\ncolor = orange\nbrightness = 2\nfoo = bar\n");
        assert_eq!(
            clamped,
            RgbLedConfig { mode: RgbLedMode::Solid, color: RgbLedColor::Orange, brightness: MIN_BRIGHTNESS }
        );
        let high = RgbLedConfig::parse("brightness = 250\n");
        assert_eq!(high.brightness, MAX_BRIGHTNESS);
        assert_eq!(RgbLedConfig::parse_control_args("bogus cyan 60"), None);
        assert_eq!(RgbLedConfig::parse_control_args("solid cyan 101"), None);
        assert_eq!(RgbLedConfig::parse_control_args("solid cyan 60 extra"), None);

        let dir = unique_temp_dir("save");
        let file = dir.join("rgb-leds.ini");
        cfg.save(&file).unwrap();
        assert_eq!(RgbLedConfig::load(&file), cfg);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mode_and_color_cycling_and_brightness_quantization_work() {
        assert_eq!(RgbLedMode::Off.cycle(1), RgbLedMode::Solid);
        assert_eq!(RgbLedMode::Off.cycle(-1), RgbLedMode::Cycle);
        assert_eq!(RgbLedColor::Cyan.cycle(-1), RgbLedColor::Green);
        assert_eq!(RgbLedColor::Green.cycle(1), RgbLedColor::Cyan);

        let mut cfg = RgbLedConfig::default();
        assert!(cfg.set_brightness_fraction(0.0));
        assert_eq!(cfg.brightness, MIN_BRIGHTNESS);
        assert!(!cfg.set_brightness_fraction(0.08));
        assert!(cfg.set_brightness_fraction(0.84));
        assert_eq!(cfg.brightness, 85);
        assert!(cfg.set_brightness_fraction(1.5));
        assert_eq!(cfg.brightness, MAX_BRIGHTNESS);
    }

    #[test]
    fn screen_off_during_in_flight_apply_powers_down_afterward() {
        use std::sync::mpsc;
        use std::time::Duration;

        #[derive(Clone, Debug, PartialEq, Eq)]
        enum Event {
            Apply(RgbLedConfig),
            PowerOff,
        }

        struct FakeBackend {
            events: mpsc::Sender<Event>,
            in_first_apply: mpsc::Sender<()>,
            release_first_apply: Mutex<Option<mpsc::Receiver<()>>>,
        }

        impl RgbBackend for FakeBackend {
            fn apply(&self, cfg: RgbLedConfig) -> io::Result<()> {
                if let Some(rx) = self.release_first_apply.lock().unwrap().take() {
                    let _ = self.in_first_apply.send(());
                    let _ = rx.recv_timeout(Duration::from_secs(5));
                }
                let _ = self.events.send(Event::Apply(cfg));
                Ok(())
            }

            fn power_off(&self) -> io::Result<()> {
                let _ = self.events.send(Event::PowerOff);
                Ok(())
            }
        }

        let (ev_tx, ev_rx) = mpsc::channel();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let initial = RgbLedConfig {
            mode: RgbLedMode::Rainbow,
            color: RgbLedColor::Cyan,
            brightness: 60,
        };
        let backend = FakeBackend {
            events: ev_tx,
            in_first_apply: entered_tx,
            release_first_apply: Mutex::new(Some(release_rx)),
        };

        let mut worker = RgbLedWorker::spawn_with_backend(backend, initial, false).unwrap();
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        worker.on_screen_off();
        let deferred = RgbLedConfig {
            mode: RgbLedMode::Solid,
            color: RgbLedColor::Purple,
            brightness: 80,
        };
        worker.apply(deferred);

        release_tx.send(()).unwrap();
        assert_eq!(ev_rx.recv_timeout(Duration::from_secs(5)).unwrap(), Event::Apply(initial));
        assert_eq!(ev_rx.recv_timeout(Duration::from_secs(5)).unwrap(), Event::PowerOff);
        assert!(ev_rx.recv_timeout(Duration::from_millis(50)).is_err());

        worker.on_screen_on(deferred);
        assert_eq!(ev_rx.recv_timeout(Duration::from_secs(5)).unwrap(), Event::Apply(deferred));

        worker.shutdown();
        assert_eq!(ev_rx.recv_timeout(Duration::from_secs(5)).unwrap(), Event::PowerOff);
    }

    #[test]
    fn starting_with_screen_off_defers_initial_apply_until_screen_on() {
        use std::sync::mpsc;
        use std::time::Duration;

        #[derive(Clone, Debug, PartialEq, Eq)]
        enum Event {
            Apply(RgbLedConfig),
            PowerOff,
        }

        struct RecordingBackend(mpsc::Sender<Event>);

        impl RgbBackend for RecordingBackend {
            fn apply(&self, cfg: RgbLedConfig) -> io::Result<()> {
                let _ = self.0.send(Event::Apply(cfg));
                Ok(())
            }

            fn power_off(&self) -> io::Result<()> {
                let _ = self.0.send(Event::PowerOff);
                Ok(())
            }
        }

        let (tx, rx) = mpsc::channel();
        let cfg = RgbLedConfig::default();
        let mut worker = RgbLedWorker::spawn_with_backend(RecordingBackend(tx), cfg, true).unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(50)).is_err(), "must not light up while screen is off");

        worker.on_screen_on(cfg);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), Event::Apply(cfg));

        worker.shutdown();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), Event::PowerOff);
    }
}
