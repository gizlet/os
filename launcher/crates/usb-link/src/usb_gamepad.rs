//! USB HID Gamepad gadget support (`/dev/hidg0`) and IPC between
//! `gizlet-launcher` and `gizlet-usb-relay.service`.
//!
//! When the handheld is in USB Device mode with the composite `CDC-NCM + HID`
//! gadget bound, `/dev/hidg0` exposes a standard 13-byte USB HID Gamepad
//! interface alongside `usb0`. Entering PC Gamepad mode in the launcher
//! streams physical button, D-pad, analog stick, and trigger states as
//! non-blocking 13-byte HID reports without interrupting USB networking.

use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, Instant};

/// Periodic resend interval so unchanged controls resynchronize promptly after
/// a USB cable unplug/replug without reopening `/dev/hidg0`.
pub const RESYNC_INTERVAL: Duration = Duration::from_millis(500);

/// Maximum time `HidWriter::send_neutral` retries when the HID endpoint is busy
/// (`EAGAIN`/`EWOULDBLOCK`) on exit before closing the descriptor.
const NEUTRAL_RETRY_TIMEOUT: Duration = Duration::from_millis(120);
const NEUTRAL_RETRY_STEP: Duration = Duration::from_millis(5);

/// Kernel character device exposed by Linux ConfigFS `f_hid` (`hid.usb0`).
pub const HID_DEVICE_PATH: &str = "/dev/hidg0";

/// Runtime state written by `gizlet-launcher` while PC Gamepad mode is active.
pub const STATE_PATH: &str = "/run/gizlet/usb-gamepad-state.json";

/// Runtime toggle request written by `gizlet-usb-relay.service` when Gizlet
/// Desktop flips the "Use as PC Gamepad" switch over the USB relay link.
pub const REQUEST_PATH: &str = "/run/gizlet/usb-gamepad-request.json";

/// Length of one USB HID Gamepad input report (no Report ID).
pub const REPORT_LEN: usize = 13;

/// USB Vendor ID, Product ID, and Device Release (`bcdDevice`) of the
/// composite `CDC-NCM + Gamepad` gadget configured by `gizlet-usb-mode`.
pub const GADGET_VENDOR_ID: u16 = 0x1d6b;
pub const GADGET_PRODUCT_ID: u16 = 0x0104;
pub const GADGET_BCD_DEVICE: u16 = 0x0200;

/// Standard 13-byte USB HID Gamepad Report Descriptor (142 bytes).
///
/// Uses explicit Button Page usages skipping Usage 3 (`BTN_C`) and Usage 6
/// (`BTN_Z`) in strictly ascending order (`1, 2, 4, 5, 7..15`) so Linux
/// `hid-input` maps every button to its exact `BTN_*` gamepad keycode AND
/// macOS IOKit, Windows DirectInput, and Linux evdev all enumerate `b0..b12`
/// in the exact same order.
///
/// Must stay byte-identical to `write_gamepad_report_desc` in
/// `rootfs/usr/lib/gizlet/gizlet-usb-mode`.
pub const REPORT_DESC: &[u8] = &[
    0x05, 0x01, // Usage Page (Generic Desktop)
    0x09, 0x05, // Usage (Game Pad)
    0xA1, 0x01, // Collection (Application)
    // 13 Explicit Buttons + 3-bit padding (2 bytes: bytes 0..1)
    0x05, 0x09, //   Usage Page (Button)
    0x09, 0x01, //   Usage (Button 1  -> Linux BTN_SOUTH / b0)
    0x09, 0x02, //   Usage (Button 2  -> Linux BTN_EAST  / b1)
    0x09, 0x04, //   Usage (Button 4  -> Linux BTN_NORTH / b2)
    0x09, 0x05, //   Usage (Button 5  -> Linux BTN_WEST  / b3)
    0x09, 0x07, //   Usage (Button 7  -> Linux BTN_TL    / b4)
    0x09, 0x08, //   Usage (Button 8  -> Linux BTN_TR    / b5)
    0x09, 0x09, //   Usage (Button 9  -> Linux BTN_TL2   / b6)
    0x09, 0x0A, //   Usage (Button 10 -> Linux BTN_TR2   / b7)
    0x09, 0x0B, //   Usage (Button 11 -> Linux BTN_SELECT/ b8)
    0x09, 0x0C, //   Usage (Button 12 -> Linux BTN_START / b9)
    0x09, 0x0D, //   Usage (Button 13 -> Linux BTN_MODE  / b10)
    0x09, 0x0E, //   Usage (Button 14 -> Linux BTN_THUMBL/ b11)
    0x09, 0x0F, //   Usage (Button 15 -> Linux BTN_THUMBR/ b12)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x01, //   Logical Maximum (1)
    0x75, 0x01, //   Report Size (1)
    0x95, 0x0D, //   Report Count (13)
    0x81, 0x02, //   Input (Data, Var, Abs)
    0x75, 0x03, //   Report Size (3)
    0x95, 0x01, //   Report Count (1)
    0x81, 0x03, //   Input (Const, Var, Abs)
    // D-pad Hat Switch (4 bits) + 4-bit padding (1 byte: byte 2)
    0x05, 0x01, //   Usage Page (Generic Desktop)
    0x09, 0x39, //   Usage (Hat Switch)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x07, //   Logical Maximum (7)
    0x35, 0x00, //   Physical Minimum (0)
    0x46, 0x3B, 0x01, //   Physical Maximum (315)
    0x65, 0x14, //   Unit (Eng Rot: Angular Pos, Degrees)
    0x75, 0x04, //   Report Size (4)
    0x95, 0x01, //   Report Count (1)
    0x81, 0x42, //   Input (Data, Var, Abs, Null State)
    0x65, 0x00, //   Unit (None)
    0x35, 0x00, //   Physical Minimum (0)
    0x45, 0x00, //   Physical Maximum (0)
    0x75, 0x04, //   Report Size (4)
    0x95, 0x01, //   Report Count (1)
    0x81, 0x03, //   Input (Const, Var, Abs)
    // Left Stick X, Y (4 bytes: bytes 3..6, signed i16 -32767..32767)
    0x09, 0x30, //   Usage (X)
    0x09, 0x31, //   Usage (Y)
    0x16, 0x01, 0x80, //   Logical Minimum (-32767)
    0x26, 0xFF, 0x7F, //   Logical Maximum (32767)
    0x75, 0x10, //   Report Size (16)
    0x95, 0x02, //   Report Count (2)
    0x81, 0x02, //   Input (Data, Var, Abs)
    // Left Trigger Z (1 byte: byte 7, unsigned u8 0..255)
    0x09, 0x32, //   Usage (Z)
    0x15, 0x00, //   Logical Minimum (0)
    0x26, 0xFF, 0x00, //   Logical Maximum (255)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x01, //   Report Count (1)
    0x81, 0x02, //   Input (Data, Var, Abs)
    // Right Stick Rx, Ry (4 bytes: bytes 8..11, signed i16 -32767..32767)
    0x09, 0x33, //   Usage (Rx)
    0x09, 0x34, //   Usage (Ry)
    0x16, 0x01, 0x80, //   Logical Minimum (-32767)
    0x26, 0xFF, 0x7F, //   Logical Maximum (32767)
    0x75, 0x10, //   Report Size (16)
    0x95, 0x02, //   Report Count (2)
    0x81, 0x02, //   Input (Data, Var, Abs)
    // Right Trigger Rz (1 byte: byte 12, unsigned u8 0..255)
    0x09, 0x35, //   Usage (Rz)
    0x15, 0x00, //   Logical Minimum (0)
    0x26, 0xFF, 0x00, //   Logical Maximum (255)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x01, //   Report Count (1)
    0x81, 0x02, //   Input (Data, Var, Abs)
    0xC0, // End Collection
];

/// Physical button bits in the 16-bit button bitmask (bytes 0..1, little-endian).
/// Ordered by strictly ascending HID Button Usage (skipping 3/BTN_C and 6/BTN_Z)
/// so Linux `hid-input`, macOS IOKit, Windows DirectInput, and SDL all assign
/// the exact same indices `b0..b12`:
///   b0=South(1), b1=East(2), b2=North(4), b3=West(5), b4=L1(7), b5=R1(8),
///   b6=L2(9), b7=R2(10), b8=Select(11), b9=Start(12), b10=Home(13),
///   b11=L3(14), b12=R3(15).
pub const BTN_SOUTH: u16 = 1 << 0;
pub const BTN_EAST: u16 = 1 << 1;
pub const BTN_NORTH: u16 = 1 << 2;
pub const BTN_WEST: u16 = 1 << 3;
pub const BTN_L1: u16 = 1 << 4;
pub const BTN_R1: u16 = 1 << 5;
pub const BTN_L2: u16 = 1 << 6;
pub const BTN_R2: u16 = 1 << 7;
pub const BTN_SELECT: u16 = 1 << 8;
pub const BTN_START: u16 = 1 << 9;
pub const BTN_HOME: u16 = 1 << 10;
pub const BTN_L3: u16 = 1 << 11;
pub const BTN_R3: u16 = 1 << 12;

/// Neutral Hat Switch value (out of 0..=7 range, triggering HID Null State).
pub const HAT_NEUTRAL: u8 = 8;

/// Normalized handheld physical controls ready to encode into a HID report.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GamepadInput {
    pub south: bool,
    pub east: bool,
    pub west: bool,
    pub north: bool,
    pub l1: bool,
    pub r1: bool,
    pub l2_button: bool,
    pub r2_button: bool,
    pub select: bool,
    pub start: bool,
    pub l3: bool,
    pub r3: bool,
    pub home: bool,
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
    /// Left stick X/Y in `-1.0..=1.0`.
    pub lx: f32,
    pub ly: f32,
    /// Right stick X/Y in `-1.0..=1.0`.
    pub rx: f32,
    pub ry: f32,
    /// Analog triggers in `0.0..=1.0`.
    pub l2_axis: f32,
    pub r2_axis: f32,
}

/// One encoded 13-byte USB HID Gamepad input report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GamepadReport {
    pub bytes: [u8; REPORT_LEN],
}

impl GamepadReport {
    /// All buttons released, hat switch neutral (8), all sticks/triggers centered/zero.
    pub const fn neutral() -> Self {
        let mut bytes = [0u8; REPORT_LEN];
        bytes[2] = HAT_NEUTRAL;
        Self { bytes }
    }

    /// Encodes normalized physical handheld controls into the 13-byte HID report.
    pub fn encode(input: &GamepadInput) -> Self {
        let l2 = input.l2_axis.max(if input.l2_button { 1.0 } else { 0.0 }).clamp(0.0, 1.0);
        let r2 = input.r2_axis.max(if input.r2_button { 1.0 } else { 0.0 }).clamp(0.0, 1.0);

        let mut buttons: u16 = 0;
        if input.south { buttons |= BTN_SOUTH; }
        if input.east { buttons |= BTN_EAST; }
        if input.west { buttons |= BTN_WEST; }
        if input.north { buttons |= BTN_NORTH; }
        if input.l1 { buttons |= BTN_L1; }
        if input.r1 { buttons |= BTN_R1; }
        if input.l2_button || l2 >= 0.5 { buttons |= BTN_L2; }
        if input.r2_button || r2 >= 0.5 { buttons |= BTN_R2; }
        if input.select { buttons |= BTN_SELECT; }
        if input.start { buttons |= BTN_START; }
        if input.l3 { buttons |= BTN_L3; }
        if input.r3 { buttons |= BTN_R3; }
        if input.home { buttons |= BTN_HOME; }

        let hat = encode_hat(input.up, input.down, input.left, input.right);
        let lx = encode_stick(input.lx);
        let ly = encode_stick(input.ly);
        let l2_u8 = encode_trigger(l2);
        let rx = encode_stick(input.rx);
        let ry = encode_stick(input.ry);
        let r2_u8 = encode_trigger(r2);

        let mut bytes = [0u8; REPORT_LEN];
        bytes[0..2].copy_from_slice(&buttons.to_le_bytes());
        bytes[2] = hat & 0x0F;
        bytes[3..5].copy_from_slice(&lx.to_le_bytes());
        bytes[5..7].copy_from_slice(&ly.to_le_bytes());
        bytes[7] = l2_u8;
        bytes[8..10].copy_from_slice(&rx.to_le_bytes());
        bytes[10..12].copy_from_slice(&ry.to_le_bytes());
        bytes[12] = r2_u8;
        Self { bytes }
    }
}

fn encode_hat(up: bool, down: bool, left: bool, right: bool) -> u8 {
    let v = (up as i8) - (down as i8);
    let h = (right as i8) - (left as i8);
    match (v, h) {
        (1, 0) => 0,   // N
        (1, 1) => 1,   // NE
        (0, 1) => 2,   // E
        (-1, 1) => 3,  // SE
        (-1, 0) => 4,  // S
        (-1, -1) => 5, // SW
        (0, -1) => 6,  // W
        (1, -1) => 7,  // NW
        _ => HAT_NEUTRAL,
    }
}

fn encode_stick(axis: f32) -> i16 {
    if !axis.is_finite() {
        return 0;
    }
    (axis.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

fn encode_trigger(pull: f32) -> u8 {
    if !pull.is_finite() {
        return 0;
    }
    (pull.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Whether the USB HID gamepad gadget device (`/dev/hidg0`) currently exists.
pub fn hid_available() -> bool {
    hid_available_at(Path::new(HID_DEVICE_PATH))
}

pub fn hid_available_at(path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::FileTypeExt;
        std::fs::metadata(path).map(|m| m.file_type().is_char_device()).unwrap_or(false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        path.exists()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GamepadStateFile {
    pub active: bool,
    #[serde(default)]
    pub pid: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GamepadRequestFile {
    pub active: bool,
    pub seq: u64,
}

pub fn write_state(active: bool) -> io::Result<()> {
    write_state_to(Path::new(STATE_PATH), active)
}

pub fn write_state_to(path: &Path, active: bool) -> io::Result<()> {
    let state = GamepadStateFile {
        active,
        pid: if active { std::process::id() } else { 0 },
    };
    let bytes = serde_json::to_vec(&state).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    gizlet_base::write_readable(path, &bytes)
}

pub fn read_active() -> bool {
    read_active_from(Path::new(STATE_PATH))
}

fn pid_is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(raw) = libc::pid_t::try_from(pid) else {
            return false;
        };
        if raw <= 0 {
            return false;
        }
        // SAFETY: signal 0 probes process existence in the current PID namespace
        // without delivering a signal or depending on `/proc` mount visibility.
        unsafe {
            libc::kill(raw, 0) == 0
                || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

pub fn read_active_from(path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else { return false };
    let Ok(state) = serde_json::from_slice::<GamepadStateFile>(&bytes) else { return false };
    if !state.active {
        return false;
    }
    if state.pid > 0 && !pid_is_alive(state.pid) {
        return false;
    }
    true
}

pub fn write_request(active: bool) -> io::Result<u64> {
    write_request_to(Path::new(REQUEST_PATH), active)
}

pub fn write_request_to(path: &Path, active: bool) -> io::Result<u64> {
    let prev = read_request_from(path).map(|r| r.seq).unwrap_or(0);
    let seq = prev.saturating_add(1);
    let req = GamepadRequestFile { active, seq };
    let bytes = serde_json::to_vec(&req).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    gizlet_base::write_readable(path, &bytes)?;
    Ok(seq)
}

pub fn read_request() -> Option<GamepadRequestFile> {
    read_request_from(Path::new(REQUEST_PATH))
}

pub fn read_request_from(path: &Path) -> Option<GamepadRequestFile> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Result of attempting to write one HID report to `/dev/hidg0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteOutcome {
    /// Report was written to the USB gadget endpoint.
    Sent,
    /// Report matched the last delivered report; no write needed.
    Unchanged,
    /// Host is not currently polling the HID endpoint (`EAGAIN`/`EWOULDBLOCK`).
    Busy,
    /// The HID gadget device disappeared or was unbound (`ENODEV`/`ESHUTDOWN`).
    Disconnected,
}

/// Non-blocking writer for `/dev/hidg0` that sends a neutral report and clears
/// runtime state automatically when dropped.
pub struct HidWriter {
    path: std::path::PathBuf,
    state_path: Option<std::path::PathBuf>,
    file: Option<File>,
    last_sent: Option<[u8; REPORT_LEN]>,
    last_sent_at: Option<Instant>,
    resync_interval: Duration,
    neutral_retry_timeout: Duration,
}

impl HidWriter {
    /// Opens `/dev/hidg0` non-blocking and publishes `active = true` to `STATE_PATH`.
    pub fn open() -> io::Result<Self> {
        Self::open_with_paths(Path::new(HID_DEVICE_PATH), Some(Path::new(STATE_PATH)))
    }

    pub fn open_with_paths(device_path: &Path, state_path: Option<&Path>) -> io::Result<Self> {
        let file = open_nonblock(device_path)?;
        if let Some(sp) = state_path {
            let _ = write_state_to(sp, true);
        }
        let mut writer = Self {
            path: device_path.to_path_buf(),
            state_path: state_path.map(Path::to_path_buf),
            file: Some(file),
            last_sent: None,
            last_sent_at: None,
            resync_interval: RESYNC_INTERVAL,
            neutral_retry_timeout: NEUTRAL_RETRY_TIMEOUT,
        };
        let _ = writer.send(&GamepadReport::neutral());
        Ok(writer)
    }

    /// Invalidates the deduplication cache so the next `send` transmits even
    /// when controls have not changed (for example after a USB cable replug).
    pub fn invalidate_cache(&mut self) {
        self.last_sent = None;
        self.last_sent_at = None;
    }

    /// Sends `report` if it differs from the last delivered report or if the
    /// periodic resynchronization interval has elapsed.
    pub fn send(&mut self, report: &GamepadReport) -> WriteOutcome {
        self.send_at(report, Instant::now())
    }

    fn send_at(&mut self, report: &GamepadReport, now: Instant) -> WriteOutcome {
        let unchanged = self.last_sent.as_ref() == Some(&report.bytes);
        let due_resync = self
            .last_sent_at
            .map_or(true, |at| now.saturating_duration_since(at) >= self.resync_interval);
        if unchanged && !due_resync {
            return WriteOutcome::Unchanged;
        }
        if self.file.is_none() {
            match open_nonblock(&self.path) {
                Ok(f) => self.file = Some(f),
                Err(_) => return WriteOutcome::Disconnected,
            }
        }
        let Some(file) = self.file.as_mut() else {
            return WriteOutcome::Disconnected;
        };
        match file.write(&report.bytes) {
            Ok(n) if n == REPORT_LEN => {
                self.last_sent = Some(report.bytes);
                self.last_sent_at = Some(now);
                WriteOutcome::Sent
            }
            Ok(_) => WriteOutcome::Busy,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => WriteOutcome::Busy,
            Err(err) => {
                if is_disconnect_error(&err) {
                    self.file = None;
                    self.last_sent = None;
                    self.last_sent_at = None;
                    WriteOutcome::Disconnected
                } else {
                    WriteOutcome::Busy
                }
            }
        }
    }

    /// Retries sending a neutral release report with bounded backpressure retries
    /// before closing so the host is not left with held buttons or axes.
    pub fn send_neutral(&mut self) -> WriteOutcome {
        let neutral = GamepadReport::neutral();
        self.invalidate_cache();
        let deadline = Instant::now() + self.neutral_retry_timeout;
        loop {
            match self.send(&neutral) {
                WriteOutcome::Sent => return WriteOutcome::Sent,
                WriteOutcome::Disconnected => return WriteOutcome::Disconnected,
                WriteOutcome::Unchanged => return WriteOutcome::Sent,
                WriteOutcome::Busy => {
                    let now = Instant::now();
                    if now >= deadline {
                        return WriteOutcome::Busy;
                    }
                    std::thread::sleep(NEUTRAL_RETRY_STEP.min(deadline - now));
                }
            }
        }
    }
}

impl Drop for HidWriter {
    fn drop(&mut self) {
        self.send_neutral();
        self.file = None;
        if let Some(sp) = &self.state_path {
            let _ = write_state_to(sp, false);
        }
    }
}

fn open_nonblock(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
    }
    #[cfg(not(unix))]
    {
        std::fs::OpenOptions::new().write(true).open(path)
    }
}

fn is_disconnect_error(err: &io::Error) -> bool {
    #[cfg(unix)]
    if let Some(code) = err.raw_os_error() {
        return matches!(code, libc::ENODEV | libc::ESHUTDOWN | libc::ENXIO | libc::EPIPE | libc::EBADF);
    }
    matches!(err.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_descriptor_totals_13_bytes_and_matches_shell_script() {
        // Parse every short item in REPORT_DESC, sum Input bit widths, and
        // verify explicit button usages match Linux hid-input's BTN_GAMEPAD map.
        let mut i = 0;
        let mut usage_page: usize = 0;
        let mut report_size: usize = 0;
        let mut report_count: usize = 0;
        let mut input_bits: usize = 0;
        let mut button_usages: Vec<usize> = Vec::new();
        while i < REPORT_DESC.len() {
            let b = REPORT_DESC[i];
            let size = match b & 0x03 {
                3 => 4,
                s => s as usize,
            };
            let kind = (b >> 2) & 0x03;
            let tag = (b >> 4) & 0x0F;
            let val = match size {
                0 => 0usize,
                1 => REPORT_DESC[i + 1] as usize,
                2 => u16::from_le_bytes([REPORT_DESC[i + 1], REPORT_DESC[i + 2]]) as usize,
                _ => panic!("unexpected 4-byte item"),
            };
            match (kind, tag) {
                (1, 0x0) => usage_page = val,
                (2, 0x0) if usage_page == 0x09 => button_usages.push(val),
                (1, 0x7) => report_size = val,
                (1, 0x9) => report_count = val,
                (0, 0x8) => input_bits += report_size * report_count,
                _ => {}
            }
            i += 1 + size;
        }
        assert_eq!(i, REPORT_DESC.len());
        assert_eq!(input_bits, REPORT_LEN * 8);
        assert_eq!(REPORT_DESC.len(), 142);

        // Linux drivers/hid/hid-input.c maps Button Page usages in Application(GamePad)
        // to BTN_GAMEPAD (0x130) + (usage - 1). Verify every bit maps to the intended
        // evdev keycode without BTN_C (0x132) or BTN_Z (0x135).
        const BTN_GAMEPAD: usize = 0x130;
        let expected_linux_codes: &[(u16, usize)] = &[
            (BTN_SOUTH, 0x130),  // BTN_SOUTH
            (BTN_EAST, 0x131),   // BTN_EAST
            (BTN_NORTH, 0x133),  // BTN_NORTH
            (BTN_WEST, 0x134),   // BTN_WEST
            (BTN_L1, 0x136),     // BTN_TL
            (BTN_R1, 0x137),     // BTN_TR
            (BTN_L2, 0x138),     // BTN_TL2
            (BTN_R2, 0x139),     // BTN_TR2
            (BTN_SELECT, 0x13A), // BTN_SELECT
            (BTN_START, 0x13B),  // BTN_START
            (BTN_HOME, 0x13C),   // BTN_MODE
            (BTN_L3, 0x13D),     // BTN_THUMBL
            (BTN_R3, 0x13E),     // BTN_THUMBR
        ];
        assert_eq!(button_usages.len(), expected_linux_codes.len());
        for (bit_idx, (&usage, &(mask, expected_code))) in button_usages.iter().zip(expected_linux_codes).enumerate() {
            assert_eq!(mask, 1u16 << bit_idx);
            assert_eq!(BTN_GAMEPAD + (usage - 1), expected_code);
        }

        // Verify gizlet-usb-mode emits the exact same bytes in a single printf call.
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../rootfs/usr/lib/gizlet/gizlet-usb-mode");
        if script.is_file() {
            let content = std::fs::read_to_string(&script).unwrap();
            let start = content.find("write_gamepad_report_desc() {").expect("helper in gizlet-usb-mode");
            let end = content[start..].find("\n}").expect("end of helper") + start;
            let body = &content[start..end];
            assert_eq!(body.matches("printf ").count(), 1, "report_desc must be written in one printf call");
            let mut decoded = Vec::new();
            let bytes = body.as_bytes();
            let mut k = 0;
            while k < bytes.len() {
                if bytes[k] == b'\\' && k + 3 < bytes.len()
                    && bytes[k + 1..k + 4].iter().all(|c| (b'0'..=b'7').contains(c))
                {
                    let oct = std::str::from_utf8(&bytes[k + 1..k + 4]).unwrap();
                    decoded.push(u8::from_str_radix(oct, 8).unwrap());
                    k += 4;
                } else {
                    k += 1;
                }
            }
            assert_eq!(decoded, REPORT_DESC, "gizlet-usb-mode octal descriptor must match REPORT_DESC");
        }
    }

    #[test]
    fn encodes_neutral_buttons_hat_sticks_and_triggers() {
        let neutral = GamepadReport::encode(&GamepadInput::default());
        assert_eq!(neutral, GamepadReport::neutral());
        assert_eq!(neutral.bytes[2], HAT_NEUTRAL);

        let full = GamepadReport::encode(&GamepadInput {
            south: true,
            east: true,
            l1: true,
            select: true,
            start: true,
            home: true,
            up: true,
            right: true,
            lx: -1.0,
            ly: 1.0,
            rx: 0.5,
            ry: -0.5,
            l2_button: true,
            r2_axis: 0.75,
            ..GamepadInput::default()
        });
        let btns = u16::from_le_bytes([full.bytes[0], full.bytes[1]]);
        assert_eq!(
            btns,
            BTN_SOUTH | BTN_EAST | BTN_L1 | BTN_L2 | BTN_R2 | BTN_SELECT | BTN_START | BTN_HOME
        );
        assert_eq!(full.bytes[2], 1); // NE
        assert_eq!(i16::from_le_bytes([full.bytes[3], full.bytes[4]]), -32767);
        assert_eq!(i16::from_le_bytes([full.bytes[5], full.bytes[6]]), 32767);
        assert_eq!(full.bytes[7], 255);
        assert_eq!(i16::from_le_bytes([full.bytes[8], full.bytes[9]]), 16384);
        assert_eq!(i16::from_le_bytes([full.bytes[10], full.bytes[11]]), -16384);
        assert_eq!(full.bytes[12], 191);

        // Opposing D-pad inputs cancel cleanly to neutral.
        let opposed = GamepadReport::encode(&GamepadInput {
            up: true,
            down: true,
            left: true,
            right: true,
            ..GamepadInput::default()
        });
        assert_eq!(opposed.bytes[2], HAT_NEUTRAL);
    }

    #[test]
    fn state_request_and_hid_writer_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("gizlet-usb-gamepad-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let state_path = tmp.join("state.json");
        let req_path = tmp.join("req.json");
        let dev_path = tmp.join("hidg0");
        std::fs::write(&dev_path, b"").unwrap();

        assert!(!read_active_from(&state_path));
        let seq1 = write_request_to(&req_path, true).unwrap();
        assert_eq!(seq1, 1);
        assert_eq!(read_request_from(&req_path), Some(GamepadRequestFile { active: true, seq: 1 }));
        let seq2 = write_request_to(&req_path, false).unwrap();
        assert_eq!(seq2, 2);
        assert_eq!(read_request_from(&req_path), Some(GamepadRequestFile { active: false, seq: 2 }));

        {
            let mut writer = HidWriter::open_with_paths(&dev_path, Some(&state_path)).unwrap();
            assert!(read_active_from(&state_path));
            // Same neutral report is deduplicated.
            assert_eq!(writer.send(&GamepadReport::neutral()), WriteOutcome::Unchanged);
            let pressed = GamepadReport::encode(&GamepadInput { south: true, ..GamepadInput::default() });
            assert_eq!(writer.send(&pressed), WriteOutcome::Sent);
            assert_eq!(writer.send(&pressed), WriteOutcome::Unchanged);
        }
        // Drop resets state to false and writes a neutral release report.
        assert!(!read_active_from(&state_path));
        // A stale state file pointing at a non-existent/invalid PID is treated as inactive.
        std::fs::write(&state_path, br#"{"active":true,"pid":4294967295}"#).unwrap();
        assert!(!read_active_from(&state_path));
        let written = std::fs::read(&dev_path).unwrap();
        assert_eq!(written.len(), REPORT_LEN * 3); // open neutral + pressed + drop neutral
        assert_eq!(&written[REPORT_LEN * 2..], &GamepadReport::neutral().bytes);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn resyncs_unchanged_report_after_interval_and_cache_invalidation() {
        let tmp = std::env::temp_dir().join(format!("gizlet-usb-gp-resync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let dev_path = tmp.join("hidg0");
        std::fs::write(&dev_path, b"").unwrap();

        let mut writer = HidWriter::open_with_paths(&dev_path, None).unwrap();
        writer.resync_interval = Duration::from_millis(200);
        let held = GamepadReport::encode(&GamepadInput { south: true, ..GamepadInput::default() });
        let t0 = Instant::now();
        assert_eq!(writer.send_at(&held, t0), WriteOutcome::Sent);
        assert_eq!(writer.send_at(&held, t0 + Duration::from_millis(50)), WriteOutcome::Unchanged);
        // After the resync interval, unchanged controls are resent so a replugged host syncs.
        assert_eq!(writer.send_at(&held, t0 + Duration::from_millis(250)), WriteOutcome::Sent);
        // Explicit invalidation (e.g. USB cable reconnect) forces an immediate resend.
        writer.invalidate_cache();
        assert_eq!(writer.send_at(&held, t0 + Duration::from_millis(260)), WriteOutcome::Sent);
        drop(writer);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[test]
    fn send_neutral_retries_under_backpressure_until_accepted() {
        use std::io::Read;
        use std::os::fd::FromRawFd;

        let mut fds: [libc::c_int; 2] = [0; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let flags = unsafe { libc::fcntl(fds[1], libc::F_GETFL) };
        assert_eq!(unsafe { libc::fcntl(fds[1], libc::F_SETFL, flags | libc::O_NONBLOCK) }, 0);
        let mut reader = unsafe { File::from_raw_fd(fds[0]) };
        let mut write_file = unsafe { File::from_raw_fd(fds[1]) };

        // Fill the pipe until non-blocking writes return WouldBlock.
        let chunk = [0xAAu8; 4096];
        let mut filled = 0usize;
        loop {
            match write_file.write(&chunk) {
                Ok(n) if n > 0 => filled += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                other => panic!("unexpected pipe fill result: {other:?}"),
            }
        }
        assert!(filled > 0);

        // Drain the pipe from a background thread after 25 ms so send_neutral hits Busy then succeeds.
        let drainer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(25));
            let mut buf = vec![0u8; filled + REPORT_LEN];
            let mut total = 0usize;
            while total < buf.len() {
                match reader.read(&mut buf[total..]) {
                    Ok(0) => break,
                    Ok(n) => total += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => panic!("pipe read failed: {e}"),
                }
            }
            buf.truncate(total);
            buf
        });

        let mut writer = HidWriter {
            path: std::path::PathBuf::from("/dev/null"),
            state_path: None,
            file: Some(write_file),
            last_sent: Some(GamepadReport::encode(&GamepadInput { south: true, ..GamepadInput::default() }).bytes),
            last_sent_at: Some(Instant::now()),
            resync_interval: RESYNC_INTERVAL,
            neutral_retry_timeout: Duration::from_millis(400),
        };
        assert_eq!(writer.send_neutral(), WriteOutcome::Sent);
        writer.file = None; // prevent Drop from writing a second neutral report into closed pipe
        let drained = drainer.join().unwrap();
        assert_eq!(&drained[drained.len() - REPORT_LEN..], &GamepadReport::neutral().bytes);
    }
}
