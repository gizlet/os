//! Joystick RGB LED ring controller for Anbernic H700 handhelds
//! (RG40XX H, RG40XX V, RG CubeXX).
//!
//! Hardware architecture:
//! - A companion microcontroller (CH32V003) drives the 16 addressable RGB LEDs
//!   (8 around the right stick + 8 around the left stick; RG40XX V mirrors the
//!   single ring across the same 16-LED frame).
//! - Mainline Linux exposes the MCU power-enable GPIO (`PI7`) as
//!   `/sys/class/leds/rgb:kbd_backlight/brightness` and UART5 (`0x05001400`,
//!   typically `/dev/ttyS2`) at 115200 8N1 raw.
//! - Built-in MCU modes run entirely on the microcontroller with zero CPU
//!   overhead:
//!   - Mode `1` (51 bytes): `[0x01, brightness, (R, G, B) * 16, checksum]` solid
//!   - Mode `3` (51 bytes): `[0x03, brightness, (R, G, B) * 16, checksum]` breathing
//!   - Mode `5` (6 bytes):  `[0x05, brightness, 0x01, 0x01, speed, checksum]` color cycle
//!   - Mode `6` (6 bytes):  `[0x06, brightness, 0x01, 0x01, speed, checksum]` rainbow chase
//! - Checksum is the wrapping 8-bit sum of all preceding bytes in the frame.
//!
//! Devices without `/sys/class/leds/rgb:kbd_backlight/brightness` + UART5
//! (`5001400.serial`) detect as unavailable and hide all RGB settings.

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

    /// Scales percentage `10..=100` to MCU brightness byte `26..=255`.
    pub fn hw_brightness(self) -> u8 {
        let pct = u16::from(self.brightness.clamp(MIN_BRIGHTNESS, MAX_BRIGHTNESS));
        ((pct * 255 + 50) / 100).clamp(1, 255) as u8
    }
}

/// Wrapping 8-bit additive checksum appended to every Anbernic H700 RGB frame.
pub fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame {
    Long([u8; 51]),
    Short([u8; 6]),
}

impl Frame {
    pub fn as_slice(&self) -> &[u8] {
        match self {
            Self::Long(buf) => buf,
            Self::Short(buf) => buf,
        }
    }
}

fn build_51(mode: u8, brightness: u8, rgb: [u8; 3]) -> Frame {
    let mut buf = [0u8; 51];
    buf[0] = mode;
    buf[1] = brightness;
    for i in 0..16 {
        let off = 2 + i * 3;
        buf[off] = rgb[0];
        buf[off + 1] = rgb[1];
        buf[off + 2] = rgb[2];
    }
    buf[50] = checksum(&buf[..50]);
    Frame::Long(buf)
}

fn build_6(mode: u8, brightness: u8, speed: u8) -> Frame {
    let mut buf = [mode, brightness, 1, 1, speed, 0];
    buf[5] = checksum(&buf[..5]);
    Frame::Short(buf)
}

pub fn off_frame() -> Frame {
    build_51(1, 0, [0, 0, 0])
}

pub fn build_frame(cfg: RgbLedConfig) -> Frame {
    let bri = cfg.hw_brightness();
    let rgb = cfg.color.rgb();
    match cfg.mode {
        RgbLedMode::Off => off_frame(),
        RgbLedMode::Solid => build_51(1, bri, rgb),
        RgbLedMode::Breathing => build_51(3, bri, rgb),
        RgbLedMode::Cycle => build_6(5, bri, DEFAULT_EFFECT_SPEED),
        RgbLedMode::Rainbow => build_6(6, bri, DEFAULT_EFFECT_SPEED),
    }
}

const UART5_DEVICE_NAME: &str = "5001400.serial";

/// Checks whether a sysfs device path points to Allwinner H700 UART5
/// (`5001400.serial` or Linux 7.x serial port `5001400.serial:0.0`).
fn path_is_uart5(path: &Path) -> bool {
    path.components().any(|c| {
        let Some(name) = c.as_os_str().to_str() else { return false };
        name == UART5_DEVICE_NAME
            || name
                .strip_prefix(UART5_DEVICE_NAME)
                .is_some_and(|rest| rest.starts_with(':'))
    })
}

/// Scans `tty_class_dir` (`/sys/class/tty`) for the `ttyS*` bound to H700
/// UART5 (`5001400.serial`) and returns its device path under `dev_dir` (`/dev`).
pub fn find_uart5_in(tty_class_dir: &Path, dev_dir: &Path) -> Option<PathBuf> {
    let mut entries: Vec<String> = fs::read_dir(tty_class_dir)
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.starts_with("ttyS"))
        .collect();
    entries.sort();
    for name in entries {
        let dev_link = tty_class_dir.join(&name).join("device");
        let matched = fs::canonicalize(&dev_link)
            .ok()
            .is_some_and(|p| path_is_uart5(&p))
            || fs::read_link(&dev_link)
                .ok()
                .is_some_and(|p| path_is_uart5(&p));
        if matched {
            return Some(dev_dir.join(name));
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hardware {
    pub power_path: PathBuf,
    pub serial_path: PathBuf,
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::time::Duration;

    const POWER_PATH: &str = "/sys/class/leds/rgb:kbd_backlight/brightness";
    const MULTI_INTENSITY_PATH: &str = "/sys/class/leds/rgb:kbd_backlight/multi_intensity";
    /// CH32V003 boot/warm-up settle time after switching PI7 (`rgb:kbd_backlight`) from 0 to 1.
    const MCU_POWER_UP_DELAY: Duration = Duration::from_millis(100);
    /// Short gap before re-sending the first frame on cold power-up.
    const MCU_COLD_RETRY_DELAY: Duration = Duration::from_millis(25);

    pub fn detect() -> Option<Hardware> {
        let power_path = PathBuf::from(POWER_PATH);
        if !power_path.exists() || Path::new(MULTI_INTENSITY_PATH).exists() {
            return None;
        }
        let serial_path = find_uart5_in(Path::new("/sys/class/tty"), Path::new("/dev"))?;
        if !serial_path.exists() {
            return None;
        }
        Some(Hardware { power_path, serial_path })
    }

    fn is_powered(power_path: &Path) -> bool {
        fs::read_to_string(power_path)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .is_some_and(|v| v > 0)
    }

    fn set_power(power_path: &Path, on: bool) -> io::Result<()> {
        fs::write(power_path, if on { b"1\n" } else { b"0\n" })
    }

    fn write_serial_frame(serial_path: &Path, bytes: &[u8]) -> io::Result<()> {
        let c_path = CString::new(serial_path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid serial path"))?;
        let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_WRONLY | libc::O_NOCTTY | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let res = (|| -> io::Result<()> {
            let mut tio: libc::termios = unsafe { std::mem::zeroed() };
            if unsafe { libc::tcgetattr(fd, &mut tio) } == 0 {
                unsafe {
                    libc::cfmakeraw(&mut tio);
                    libc::cfsetospeed(&mut tio, libc::B115200);
                    libc::cfsetispeed(&mut tio, libc::B115200);
                }
                tio.c_cflag &= !(libc::PARENB | libc::CSTOPB | libc::CSIZE | libc::CRTSCTS);
                tio.c_cflag |= libc::CS8 | libc::CLOCAL;
                tio.c_iflag &= !(libc::IXON | libc::IXOFF | libc::IXANY);
                let _ = unsafe { libc::tcsetattr(fd, libc::TCSANOW, &tio) };
            }
            let mut written = 0;
            while written < bytes.len() {
                let n = unsafe {
                    libc::write(
                        fd,
                        bytes[written..].as_ptr().cast(),
                        bytes.len() - written,
                    )
                };
                if n < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(err);
                }
                if n == 0 {
                    return Err(io::Error::new(io::ErrorKind::WriteZero, "short UART write"));
                }
                written += n as usize;
            }
            let _ = unsafe { libc::tcdrain(fd) };
            Ok(())
        })();
        unsafe { libc::close(fd) };
        res
    }

    pub fn apply(hw: &Hardware, cfg: RgbLedConfig) -> io::Result<()> {
        if !cfg.mode.is_lit() {
            if is_powered(&hw.power_path) {
                let _ = write_serial_frame(&hw.serial_path, off_frame().as_slice());
            }
            return set_power(&hw.power_path, false);
        }

        let was_powered = is_powered(&hw.power_path);
        if !was_powered {
            set_power(&hw.power_path, true)?;
            thread::sleep(MCU_POWER_UP_DELAY);
        }

        let frame = build_frame(cfg);
        write_serial_frame(&hw.serial_path, frame.as_slice())?;
        if !was_powered {
            // Re-send once on cold power-up in case the MCU dropped bytes right after reset.
            thread::sleep(MCU_COLD_RETRY_DELAY);
            let _ = write_serial_frame(&hw.serial_path, frame.as_slice());
        }
        Ok(())
    }

    pub fn power_off(hw: &Hardware) -> io::Result<()> {
        set_power(&hw.power_path, false)
    }
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use super::*;

    pub fn detect() -> Option<Hardware> {
        None
    }

    pub fn apply(_hw: &Hardware, _cfg: RgbLedConfig) -> io::Result<()> {
        Ok(())
    }

    pub fn power_off(_hw: &Hardware) -> io::Result<()> {
        Ok(())
    }
}

pub fn detect() -> Option<Hardware> {
    platform::detect()
}

pub fn is_available() -> bool {
    detect().is_some()
}

impl Hardware {
    pub fn apply(&self, cfg: RgbLedConfig) -> io::Result<()> {
        platform::apply(self, cfg)
    }

    pub fn power_off(&self) -> io::Result<()> {
        platform::power_off(self)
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

/// Coalescing background worker that drives the RGB MCU without blocking the
/// system UI loop during the 100 ms cold power-up settle or UART drain.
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
    /// without re-powering the MCU.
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
    /// the MCU is still cut off even if a lit apply was already in flight.
    pub fn on_screen_off(&self) {
        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.screen_off = true;
        guard.seq = guard.seq.wrapping_add(1);
        cv.notify_one();
    }

    /// Marks the screen awake and forces a full re-apply of `cfg` to the MCU.
    pub fn on_screen_on(&self, cfg: RgbLedConfig) {
        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.screen_off = false;
        guard.desired = cfg;
        guard.seq = guard.seq.wrapping_add(1);
        cv.notify_one();
    }

    /// Powers down the RGB MCU and joins the worker thread.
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
                if let Err(err) = backend.power_off() {
                    eprintln!("rgb leds: power off failed: {err}");
                }
            }
        }
    }
    let _ = backend.power_off();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("gizlet-rgb-test-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn checksum_wraps_modulo_256() {
        assert_eq!(checksum(&[1, 0]), 1);
        assert_eq!(checksum(&[200, 100]), 44);
        assert_eq!(checksum(&[0x06, 0x99, 0x01, 0x01, 0x40]), 0xE1);
    }

    #[test]
    fn solid_and_breathing_frames_are_51_bytes_with_valid_checksum() {
        let solid = build_frame(RgbLedConfig {
            mode: RgbLedMode::Solid,
            color: RgbLedColor::Cyan,
            brightness: 100,
        });
        let bytes = solid.as_slice();
        assert_eq!(bytes.len(), 51);
        assert_eq!(bytes[0], 1);
        assert_eq!(bytes[1], 255);
        for i in 0..16 {
            assert_eq!(&bytes[2 + i * 3..5 + i * 3], &[0, 216, 255]);
        }
        assert_eq!(bytes[50], checksum(&bytes[..50]));

        let breath = build_frame(RgbLedConfig {
            mode: RgbLedMode::Breathing,
            color: RgbLedColor::Red,
            brightness: 50,
        });
        let bytes = breath.as_slice();
        assert_eq!(bytes.len(), 51);
        assert_eq!(bytes[0], 3);
        assert_eq!(bytes[1], 128);
        assert_eq!(&bytes[2..5], &[255, 36, 36]);
        assert_eq!(bytes[50], checksum(&bytes[..50]));
    }

    #[test]
    fn rainbow_cycle_and_off_frames_match_anbernic_h700_mcu_protocol() {
        let rainbow = build_frame(RgbLedConfig {
            mode: RgbLedMode::Rainbow,
            color: RgbLedColor::Cyan,
            brightness: 60,
        });
        let b = rainbow.as_slice();
        assert_eq!(b.len(), 6);
        assert_eq!(&b[..5], &[6, 153, 1, 1, DEFAULT_EFFECT_SPEED]);
        assert_eq!(b[5], checksum(&b[..5]));

        let cycle = build_frame(RgbLedConfig {
            mode: RgbLedMode::Cycle,
            color: RgbLedColor::White,
            brightness: 80,
        });
        let b = cycle.as_slice();
        assert_eq!(b.len(), 6);
        assert_eq!(&b[..5], &[5, 204, 1, 1, DEFAULT_EFFECT_SPEED]);
        assert_eq!(b[5], checksum(&b[..5]));

        let off = build_frame(RgbLedConfig {
            mode: RgbLedMode::Off,
            color: RgbLedColor::Green,
            brightness: 100,
        });
        let b = off.as_slice();
        assert_eq!(b.len(), 51);
        assert_eq!(b[0], 1);
        assert_eq!(b[1], 0);
        assert!(b[2..50].iter().all(|&v| v == 0));
        assert_eq!(b[50], 1);
    }

    #[test]
    fn config_round_trips_ini_and_control_args_and_clamps_values() {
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

    #[cfg(unix)]
    #[test]
    fn find_uart5_matches_mainline_and_linux7_serial_port_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = unique_temp_dir("uart5");
        let tty = dir.join("tty");
        let dev = dir.join("dev");
        fs::create_dir_all(tty.join("ttyS0")).unwrap();
        fs::create_dir_all(tty.join("ttyS1")).unwrap();
        fs::create_dir_all(tty.join("ttyS2")).unwrap();

        let uart0 = dir.join("soc/5000000.serial");
        let uart1 = dir.join("soc/5000400.serial");
        let uart5 = dir.join("soc/5001400.serial:0.0");
        fs::create_dir_all(&uart0).unwrap();
        fs::create_dir_all(&uart1).unwrap();
        fs::create_dir_all(&uart5).unwrap();

        symlink(&uart0, tty.join("ttyS0/device")).unwrap();
        symlink(&uart1, tty.join("ttyS1/device")).unwrap();
        symlink(&uart5, tty.join("ttyS2/device")).unwrap();

        assert_eq!(find_uart5_in(&tty, &dev), Some(dev.join("ttyS2")));

        // Removing ttyS2 yields None (never mis-picks uart0/uart1).
        fs::remove_dir_all(tty.join("ttyS2")).unwrap();
        assert_eq!(find_uart5_in(&tty, &dev), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn screen_off_during_in_flight_apply_powers_down_mcu_afterward() {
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
        // Wait until the worker has popped the initial lit apply and released its mutex.
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        // Screen turns off while the initial lit apply is still in flight.
        worker.on_screen_off();
        // A settings update arriving while screen is off must NOT re-light the MCU.
        let deferred = RgbLedConfig {
            mode: RgbLedMode::Solid,
            color: RgbLedColor::Purple,
            brightness: 80,
        };
        worker.apply(deferred);

        // Allow the in-flight apply to finish; the worker must immediately power off the MCU.
        release_tx.send(()).unwrap();
        assert_eq!(ev_rx.recv_timeout(Duration::from_secs(5)).unwrap(), Event::Apply(initial));
        assert_eq!(ev_rx.recv_timeout(Duration::from_secs(5)).unwrap(), Event::PowerOff);
        assert!(ev_rx.recv_timeout(Duration::from_millis(50)).is_err());

        // Waking the screen restores the active config.
        worker.on_screen_on(deferred);
        assert_eq!(ev_rx.recv_timeout(Duration::from_secs(5)).unwrap(), Event::Apply(deferred));

        // Clean shutdown powers off the MCU.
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
