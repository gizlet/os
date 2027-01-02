//! Hardware-agnostic gamepad normalization, multi-node aggregation, and slot routing.
//!
//! Translates raw Linux `EV_KEY` / `EV_ABS` / `EV_SW` streams from any built-in SoC
//! joypad (RK3326, H700, RK3566, A133P, RG351V, RG351MP) or external Bluetooth/USB
//! controller into the single canonical Xbox 360 virtual gamepad state (`CanonicalState`).
//!
//! Pure Rust with zero OS syscalls so the entire state machine runs under `cargo test`
//! on every host platform.

use super::app_input::{AppInputProfile, ButtonBinding, GameButton};
use super::config::{DeviceProfile, InputdConfig, MAX_SLOTS};
use super::fn_tap::{FnTapFilter, FnTapOutput};
use super::virtual_fn::{SelectHoldFilter, SelectPreSync};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Instant;

// Standard Linux evdev constants (linux/input-event-codes.h).
pub const EV_KEY: u16 = 0x01;
pub const EV_ABS: u16 = 0x03;
pub const EV_SW: u16 = 0x05;

pub const KEY_BACK: u16 = 158;
pub const KEY_HOMEPAGE: u16 = 172;

pub const BTN_SOUTH: u16 = 0x130;
pub const BTN_EAST: u16 = 0x131;
pub const BTN_NORTH: u16 = 0x133;
pub const BTN_WEST: u16 = 0x134;
pub const BTN_TL: u16 = 0x136;
pub const BTN_TR: u16 = 0x137;
pub const BTN_TL2: u16 = 0x138;
pub const BTN_TR2: u16 = 0x139;
pub const BTN_SELECT: u16 = 0x13a;
pub const BTN_START: u16 = 0x13b;
pub const BTN_MODE: u16 = 0x13c;
pub const BTN_THUMBL: u16 = 0x13d;
pub const BTN_THUMBR: u16 = 0x13e;

pub const BTN_DPAD_UP: u16 = 0x220;
pub const BTN_DPAD_DOWN: u16 = 0x221;
pub const BTN_DPAD_LEFT: u16 = 0x222;
pub const BTN_DPAD_RIGHT: u16 = 0x223;

pub const BTN_TRIGGER_HAPPY1: u16 = 0x2c0;
pub const BTN_TRIGGER_HAPPY2: u16 = 0x2c1;

pub const SW_KEYPAD_SLIDE: u16 = 0x0a;

pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const ABS_Z: u16 = 0x02;
pub const ABS_RX: u16 = 0x03;
pub const ABS_RY: u16 = 0x04;
pub const ABS_RZ: u16 = 0x05;
pub const ABS_GAS: u16 = 0x09;
pub const ABS_BRAKE: u16 = 0x0a;
pub const ABS_HAT0X: u16 = 0x10;
pub const ABS_HAT0Y: u16 = 0x11;

pub const BUS_USB: u16 = 0x03;
pub const BUS_BLUETOOTH: u16 = 0x05;
pub const BUS_VIRTUAL: u16 = 0x06;
pub const BUS_I2C: u16 = 0x18;
pub const BUS_HOST: u16 = 0x19;

/// Internal USB HID gamepad VID:PID used by Anbernic RG351V (`oshpb-hid.c`).
pub const RG351V_OSHPB_VENDOR: u16 = 0x1209;
pub const RG351V_OSHPB_PRODUCT: u16 = 0x3100;

/// Microsoft USB Vendor ID (`xpad.c` swaps `BTN_NORTH`/`BTN_WEST` relative to compass).
pub const USB_VENDOR_MICROSOFT: u16 = 0x045e;

/// How a physical controller connects to the handheld.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    Builtin,
    Bluetooth,
    Usb,
    Remote,
    Other,
}

/// Metadata & hardware capabilities of one grouped physical controller.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhysicalDeviceInfo {
    pub id: String,
    pub name: String,
    pub transport: Transport,
    pub bustype: u16,
    pub vendor: u16,
    pub product: u16,
    pub version: u16,
    pub has_sticks: bool,
    pub has_right_stick: bool,
    pub has_dpad: bool,
    pub has_rumble: bool,
    pub has_f1: bool,
    pub has_f2: bool,
    pub has_fn_switch: bool,
    pub connected: bool,
}

/// Canonical Xbox 360-compatible virtual gamepad state emitted on `/dev/uinput`.
///
/// Face buttons always preserve exact physical compass semantics:
/// `south` = Bottom, `east` = Right, `north` = Top, `west` = Left.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CanonicalState {
    pub south: bool,
    pub east: bool,
    pub north: bool,
    pub west: bool,
    pub l1: bool,
    pub r1: bool,
    pub select: bool,
    pub start: bool,
    pub mode: bool,
    pub l3: bool,
    pub r3: bool,
    pub hat_x: i8,
    pub hat_y: i8,
    pub lx: i16,
    pub ly: i16,
    pub rx: i16,
    pub ry: i16,
    pub lt: u8,
    pub rt: u8,
}

impl CanonicalState {
    /// Merges another normalized controller's state into `self` (for `MirrorP1` or
    /// multi-device slot aggregation).
    pub fn merge(&mut self, other: &CanonicalState) {
        self.south |= other.south;
        self.east |= other.east;
        self.north |= other.north;
        self.west |= other.west;
        self.l1 |= other.l1;
        self.r1 |= other.r1;
        self.select |= other.select;
        self.start |= other.start;
        self.mode |= other.mode;
        self.l3 |= other.l3;
        self.r3 |= other.r3;
        self.hat_x = (self.hat_x + other.hat_x).clamp(-1, 1);
        self.hat_y = (self.hat_y + other.hat_y).clamp(-1, 1);
        self.lx = pick_stronger_axis(self.lx, other.lx);
        self.ly = pick_stronger_axis(self.ly, other.ly);
        self.rx = pick_stronger_axis(self.rx, other.rx);
        self.ry = pick_stronger_axis(self.ry, other.ry);
        self.lt = self.lt.max(other.lt);
        self.rt = self.rt.max(other.rt);
    }

    /// Reads one canonical digital button (analog triggers threshold at 128).
    pub fn read_button(&self, button: GameButton) -> bool {
        match button {
            GameButton::A => self.east,
            GameButton::B => self.south,
            GameButton::X => self.north,
            GameButton::Y => self.west,
            GameButton::L1 => self.l1,
            GameButton::R1 => self.r1,
            GameButton::L2 => self.lt >= 128,
            GameButton::R2 => self.rt >= 128,
            GameButton::L3 => self.l3,
            GameButton::R3 => self.r3,
            GameButton::Select => self.select,
            GameButton::Start => self.start,
            GameButton::Up => self.hat_y < 0,
            GameButton::Down => self.hat_y > 0,
            GameButton::Left => self.hat_x < 0,
            GameButton::Right => self.hat_x > 0,
        }
    }

    /// Applies Layer 2 (`AppInputProfile`) onto this Layer 1 normalized canonical
    /// state: remaps all 16 game buttons (preserving smooth `0..255` analog values
    /// for `L2`/`R2`), applies post-remap `dpad_as_left_stick`, and never touches
    /// system-reserved `mode` (`FN`) or right stick axes.
    pub fn apply_app_profile(&self, profile: &AppInputProfile) -> CanonicalState {
        let eval_digital = |target: GameButton| -> bool {
            match profile.binding_of(target) {
                ButtonBinding::Unbound => false,
                ButtonBinding::Source(src) => self.read_button(src),
            }
        };
        let eval_trigger = |target: GameButton| -> u8 {
            match profile.binding_of(target) {
                ButtonBinding::Unbound => 0,
                ButtonBinding::Source(GameButton::L2) => self.lt,
                ButtonBinding::Source(GameButton::R2) => self.rt,
                ButtonBinding::Source(src) => {
                    if self.read_button(src) {
                        255
                    } else {
                        0
                    }
                }
            }
        };

        let up = eval_digital(GameButton::Up);
        let down = eval_digital(GameButton::Down);
        let left = eval_digital(GameButton::Left);
        let right = eval_digital(GameButton::Right);
        let hx = (i8::from(right) - i8::from(left)).clamp(-1, 1);
        let hy = (i8::from(down) - i8::from(up)).clamp(-1, 1);

        let (hat_x, hat_y, lx, ly) = if profile.effective_dpad_stick() {
            let lx = if hx != 0 || hy != 0 {
                if hx < 0 { -32767 } else if hx > 0 { 32767 } else { 0 }
            } else {
                self.lx
            };
            let ly = if hx != 0 || hy != 0 {
                if hy < 0 { -32767 } else if hy > 0 { 32767 } else { 0 }
            } else {
                self.ly
            };
            (0, 0, lx, ly)
        } else {
            (hx, hy, self.lx, self.ly)
        };

        CanonicalState {
            east: eval_digital(GameButton::A),
            south: eval_digital(GameButton::B),
            north: eval_digital(GameButton::X),
            west: eval_digital(GameButton::Y),
            l1: eval_digital(GameButton::L1),
            r1: eval_digital(GameButton::R1),
            select: eval_digital(GameButton::Select),
            start: eval_digital(GameButton::Start),
            mode: self.mode,
            l3: eval_digital(GameButton::L3),
            r3: eval_digital(GameButton::R3),
            hat_x,
            hat_y,
            lx,
            ly,
            rx: self.rx,
            ry: self.ry,
            lt: eval_trigger(GameButton::L2),
            rt: eval_trigger(GameButton::R2),
        }
    }

    /// Computes intermediate virtual-gamepad reports required by `SelectPreSync`
    /// (`PressSelectFirst` / `TapSelectFirst` / `ReleaseSelectFirst`), passing
    /// the synthetic physical `SELECT` pulse through the active Layer 2 profile
    /// so every `SELECT`-derived button, trigger, hat direction, or left-stick
    /// axis (`dpad_as_left_stick`) is cleanly pulsed or released before the
    /// companion report.
    pub fn select_pre_sync_reports(
        base: CanonicalState,
        pre_sync: SelectPreSync,
        active_profile: Option<&AppInputProfile>,
    ) -> Vec<CanonicalState> {
        if pre_sync == SelectPreSync::None {
            return Vec::new();
        }
        let raw = CanonicalState { select: true, ..CanonicalState::default() };
        let pulse = match active_profile {
            Some(prof) => raw.apply_app_profile(prof),
            None => raw,
        };
        match pre_sync {
            SelectPreSync::PressSelectFirst => {
                let mut pre = base;
                pre.merge(&pulse);
                vec![pre]
            }
            SelectPreSync::TapSelectFirst => {
                let mut pre = base;
                pre.merge(&pulse);
                vec![pre, base]
            }
            SelectPreSync::ReleaseSelectFirst => {
                let mut pre = base;
                if pulse.select { pre.select = false; }
                if pulse.south { pre.south = false; }
                if pulse.east { pre.east = false; }
                if pulse.north { pre.north = false; }
                if pulse.west { pre.west = false; }
                if pulse.l1 { pre.l1 = false; }
                if pulse.r1 { pre.r1 = false; }
                if pulse.start { pre.start = false; }
                if pulse.l3 { pre.l3 = false; }
                if pulse.r3 { pre.r3 = false; }
                if pulse.lt > 0 { pre.lt = 0; }
                if pulse.rt > 0 { pre.rt = 0; }
                if pulse.hat_x != 0 && pre.hat_x == pulse.hat_x {
                    pre.hat_x = 0;
                }
                if pulse.hat_y != 0 && pre.hat_y == pulse.hat_y {
                    pre.hat_y = 0;
                }
                if pulse.lx != 0 && pre.lx.signum() == pulse.lx.signum() {
                    pre.lx = 0;
                }
                if pulse.ly != 0 && pre.ly.signum() == pulse.ly.signum() {
                    pre.ly = 0;
                }
                vec![pre]
            }
            SelectPreSync::None => Vec::new(),
        }
    }
}

fn pick_stronger_axis(a: i16, b: i16) -> i16 {
    if b.unsigned_abs() > a.unsigned_abs() { b } else { a }
}

/// Edge event from a board's extended function keys or physical slide switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtEvent {
    F1Pressed,
    F2Pressed,
    FnSwitchChanged(bool),
}

/// Raw evdev event forwarded to Launcher diagnostics (`Page::ButtonTest`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawPhysicalEvent {
    pub device_id: String,
    pub code: String,
    pub pressed: bool,
}

/// One Linux `EV_ABS` axis descriptor and current raw value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AbsAxis {
    pub value: i32,
    pub min: i32,
    pub max: i32,
    pub flat: i32,
}

impl AbsAxis {
    /// Normalizes a centered analog stick axis to `-1.0..=1.0`, honoring the
    /// kernel driver's `flat` deadzone.
    pub fn centered_f32(self) -> f32 {
        let half = (self.max - self.min) as f32 / 2.0;
        if half <= 0.0 {
            return 0.0;
        }
        let mid = self.min as f32 + half;
        let delta = self.value as f32 - mid;
        if delta.abs() <= self.flat as f32 {
            0.0
        } else {
            (delta / half).clamp(-1.0, 1.0)
        }
    }

    /// Normalizes a 0..max analog trigger axis to `0..=255`.
    pub fn ranged_u8(self) -> u8 {
        let span = (self.max - self.min) as f32;
        if span <= 0.0 {
            return 0;
        }
        let norm = ((self.value - self.min) as f32 / span).clamp(0.0, 1.0);
        (norm * 255.0).round() as u8
    }

    /// Whether the axis currently rests near the midpoint of `[min, max]`
    /// (characteristic of unsigned centered sticks such as `0..255` at `127/128`,
    /// unlike 0-resting analog triggers).
    pub fn looks_centered(self) -> bool {
        let half = (self.max - self.min) as f32 / 2.0;
        if half <= 0.0 {
            return false;
        }
        let mid = self.min as f32 + half;
        (self.value as f32 - mid).abs() <= (half * 0.25).max(self.flat as f32)
    }
}

/// How a physical controller maps its right stick and analog triggers across `EV_ABS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RightStickLayout {
    /// Standard Linux gamepad (`ABS_RX`/`ABS_RY` right stick, `ABS_Z`/`ABS_RZ` analog triggers).
    Standard,
    /// Xbox One/Series BLE HID (`ABS_Z`/`ABS_RZ` right stick, `ABS_BRAKE`/`ABS_GAS` analog triggers).
    BrakeGas,
    /// DirectInput / Logitech Dual Action (`ABS_Z`/`ABS_RZ` right stick, digital `BTN_TL2`/`BTN_TR2` triggers only).
    ZrzNoAnalogTriggers,
}

pub fn detect_right_stick_layout(
    abs: &BTreeMap<u16, AbsAxis>,
    has_digital_or_declared_right_stick: bool,
) -> RightStickLayout {
    if abs.contains_key(&ABS_RX) || abs.contains_key(&ABS_RY) {
        return RightStickLayout::Standard;
    }
    if abs.contains_key(&ABS_BRAKE) && abs.contains_key(&ABS_GAS) {
        return RightStickLayout::BrakeGas;
    }
    if let (Some(z), Some(rz)) = (abs.get(&ABS_Z), abs.get(&ABS_RZ)) {
        if has_digital_or_declared_right_stick
            || z.min < 0
            || rz.min < 0
            || (z.looks_centered() && rz.looks_centered())
        {
            return RightStickLayout::ZrzNoAnalogTriggers;
        }
    }
    RightStickLayout::Standard
}

fn apply_radial_deadzone(x: f32, y: f32, deadzone: f32) -> (i16, i16) {
    let dz = deadzone.clamp(0.0, 0.9);
    let mag = (x * x + y * y).sqrt();
    if mag <= dz || mag <= 1e-6 {
        return (0, 0);
    }
    let scaled = ((mag - dz) / (1.0 - dz)).clamp(0.0, 1.0);
    let nx = (x / mag * scaled).clamp(-1.0, 1.0);
    let ny = (y / mag * scaled).clamp(-1.0, 1.0);
    let to_i16 = |v: f32| -> i16 {
        if v <= -1.0 {
            -32767
        } else if v >= 1.0 {
            32767
        } else {
            (v * 32767.0).round() as i16
        }
    };
    (to_i16(nx), to_i16(ny))
}

/// Computes a stable logical device ID & transport for an evdev node so sibling
/// interfaces of the same physical controller (e.g. a Bluetooth gamepad's split
/// Consumer Control `KEY_HOMEPAGE` node or Brick Pro's FN switch) merge cleanly.
pub fn classify_physical_group(
    bustype: u16,
    vendor: u16,
    product: u16,
    name: &str,
    uniq: &str,
    usb_parent: Option<&str>,
) -> (String, Transport) {
    let is_builtin = matches!(bustype, BUS_HOST | BUS_I2C)
        || (bustype == BUS_USB && vendor == RG351V_OSHPB_VENDOR && product == RG351V_OSHPB_PRODUCT)
        || name.starts_with("TRIMUI Brick Pro");
    if is_builtin {
        return ("builtin".to_string(), Transport::Builtin);
    }
    if bustype == BUS_BLUETOOTH {
        let trimmed = uniq.trim();
        if !trimmed.is_empty() {
            return (format!("bt:{}", trimmed.to_ascii_uppercase()), Transport::Bluetooth);
        }
        return (format!("bt:{vendor:04x}:{product:04x}"), Transport::Bluetooth);
    }
    if bustype == BUS_USB {
        if let Some(parent) = usb_parent.filter(|s| !s.is_empty()) {
            return (format!("usb:{vendor:04x}:{product:04x}:{parent}"), Transport::Usb);
        }
        let trimmed = uniq.trim();
        if !trimmed.is_empty() {
            return (format!("usb:{vendor:04x}:{product:04x}:{trimmed}"), Transport::Usb);
        }
        return (format!("usb:{vendor:04x}:{product:04x}"), Transport::Usb);
    }
    (format!("dev:{bustype:04x}:{vendor:04x}:{product:04x}"), Transport::Other)
}

/// Whether the kernel driver for `(bustype, vendor, name)` historically swaps
/// `BTN_NORTH` (`0x133` = `BTN_X`) and `BTN_WEST` (`0x134` = `BTN_Y`) relative
/// to Linux's physical compass positions (true for Linux `xpad` Xbox controllers).
pub fn has_xpad_xy_quirk(bustype: u16, vendor: u16, name: &str) -> bool {
    if bustype == BUS_HOST || bustype == BUS_I2C {
        return false;
    }
    if vendor == USB_VENDOR_MICROSOFT {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    lower.contains("x-box") || lower.contains("xbox 360") || lower.contains("xbox one")
}

/// Live raw state for one grouped physical controller (combining its primary
/// gamepad node and any sibling Consumer Control / FN switch nodes).
#[derive(Clone, Debug)]
pub struct PhysicalDeviceState {
    pub info: PhysicalDeviceInfo,
    pub xpad_xy_quirk: bool,
    pub right_stick_layout: RightStickLayout,
    // Raw button flags
    south: bool,
    east: bool,
    north: bool,
    west: bool,
    l1: bool,
    r1: bool,
    l2_btn: bool,
    r2_btn: bool,
    select: bool,
    start: bool,
    mode: bool,
    homepage: bool,
    l3: bool,
    r3: bool,
    dpad_up: bool,
    dpad_down: bool,
    dpad_left: bool,
    dpad_right: bool,
    f1: bool,
    f2: bool,
    fn_switch: Option<bool>,
    // Raw analog axes
    pub abs: BTreeMap<u16, AbsAxis>,
}

impl PhysicalDeviceState {
    pub fn new(info: PhysicalDeviceInfo, abs: BTreeMap<u16, AbsAxis>) -> Self {
        let xpad_xy_quirk = has_xpad_xy_quirk(info.bustype, info.vendor, &info.name);
        let right_stick_layout = detect_right_stick_layout(&abs, info.has_right_stick);
        Self {
            info,
            xpad_xy_quirk,
            right_stick_layout,
            south: false,
            east: false,
            north: false,
            west: false,
            l1: false,
            r1: false,
            l2_btn: false,
            r2_btn: false,
            select: false,
            start: false,
            mode: false,
            homepage: false,
            l3: false,
            r3: false,
            dpad_up: false,
            dpad_down: false,
            dpad_left: false,
            dpad_right: false,
            f1: false,
            f2: false,
            fn_switch: None,
            abs,
        }
    }

    /// Applies one Linux evdev event, returning any extended-key edge event and
    /// optional human-readable code name for diagnostics.
    pub fn apply_event(&mut self, ev_type: u16, code: u16, value: i32) -> (Option<ExtEvent>, Option<&'static str>) {
        match ev_type {
            EV_KEY => {
                if value == 2 {
                    return (None, None);
                }
                let down = value != 0;
                match code {
                    BTN_SOUTH => {
                        self.south = down;
                        (None, Some("south"))
                    }
                    BTN_EAST => {
                        self.east = down;
                        (None, Some("east"))
                    }
                    BTN_NORTH => {
                        if self.xpad_xy_quirk {
                            self.west = down;
                            (None, Some("west"))
                        } else {
                            self.north = down;
                            (None, Some("north"))
                        }
                    }
                    BTN_WEST => {
                        if self.xpad_xy_quirk {
                            self.north = down;
                            (None, Some("north"))
                        } else {
                            self.west = down;
                            (None, Some("west"))
                        }
                    }
                    BTN_TL => {
                        self.l1 = down;
                        (None, Some("l1"))
                    }
                    BTN_TR => {
                        self.r1 = down;
                        (None, Some("r1"))
                    }
                    BTN_TL2 => {
                        self.l2_btn = down;
                        (None, Some("l2"))
                    }
                    BTN_TR2 => {
                        self.r2_btn = down;
                        (None, Some("r2"))
                    }
                    BTN_SELECT | KEY_BACK => {
                        self.select = down;
                        (None, Some("select"))
                    }
                    BTN_START => {
                        self.start = down;
                        (None, Some("start"))
                    }
                    BTN_MODE => {
                        self.mode = down;
                        (None, Some("home"))
                    }
                    KEY_HOMEPAGE => {
                        self.homepage = down;
                        (None, Some("home"))
                    }
                    BTN_THUMBL => {
                        self.l3 = down;
                        (None, Some("l3"))
                    }
                    BTN_THUMBR => {
                        self.r3 = down;
                        (None, Some("r3"))
                    }
                    BTN_DPAD_UP => {
                        self.dpad_up = down;
                        (None, Some("dpad_up"))
                    }
                    BTN_DPAD_DOWN => {
                        self.dpad_down = down;
                        (None, Some("dpad_down"))
                    }
                    BTN_DPAD_LEFT => {
                        self.dpad_left = down;
                        (None, Some("dpad_left"))
                    }
                    BTN_DPAD_RIGHT => {
                        self.dpad_right = down;
                        (None, Some("dpad_right"))
                    }
                    BTN_TRIGGER_HAPPY1 => {
                        let edge = down && !self.f1;
                        self.f1 = down;
                        (edge.then_some(ExtEvent::F1Pressed), Some("f1"))
                    }
                    BTN_TRIGGER_HAPPY2 => {
                        let edge = down && !self.f2;
                        self.f2 = down;
                        (edge.then_some(ExtEvent::F2Pressed), Some("f2"))
                    }
                    _ => (None, None),
                }
            }
            EV_ABS => {
                if let Some(axis) = self.abs.get_mut(&code) {
                    axis.value = value;
                }
                (None, None)
            }
            EV_SW => {
                if code == SW_KEYPAD_SLIDE {
                    let on = value != 0;
                    let changed = self.fn_switch.is_some_and(|prev| prev != on);
                    self.fn_switch = Some(on);
                    let evt = changed.then_some(ExtEvent::FnSwitchChanged(on));
                    return (evt, Some("fn_switch"));
                }
                (None, None)
            }
            _ => (None, None),
        }
    }

    /// Sets initial slide-switch state without firing a spurious edge transition on boot.
    pub fn seed_fn_switch(&mut self, on: bool) {
        self.fn_switch = Some(on);
    }

    /// Seeds initially held physical button codes queried via `EVIOCGKEY` when
    /// opening a device (e.g. SELECT held from power-on for boot recovery),
    /// without firing edge `ExtEvent` actions.
    pub fn seed_keys(&mut self, pressed_codes: &[u16]) {
        for &code in pressed_codes {
            let _ = self.apply_event(EV_KEY, code, 1);
        }
    }

    /// Clears all cached button flags before re-seeding live kernel state after `SYN_DROPPED`.
    pub fn reset_buttons(&mut self) {
        self.south = false;
        self.east = false;
        self.north = false;
        self.west = false;
        self.l1 = false;
        self.r1 = false;
        self.l2_btn = false;
        self.r2_btn = false;
        self.select = false;
        self.start = false;
        self.mode = false;
        self.homepage = false;
        self.l3 = false;
        self.r3 = false;
        self.dpad_up = false;
        self.dpad_down = false;
        self.dpad_left = false;
        self.dpad_right = false;
        self.f1 = false;
        self.f2 = false;
    }

    /// Updates a tracked axis value during `SYN_DROPPED` resynchronization.
    pub fn resync_abs(&mut self, code: u16, value: i32) {
        if let Some(ax) = self.abs.get_mut(&code) {
            ax.value = value;
        }
    }

    pub fn fn_switch_state(&self) -> Option<bool> {
        self.fn_switch
    }

    /// Whether the normalized `SELECT` key (`BTN_SELECT` or `KEY_BACK` alias) is
    /// currently held on this physical device.
    pub fn select_held(&self) -> bool {
        self.select
    }

    /// Whether the physical `FN` / Home key (`BTN_MODE` or `KEY_HOMEPAGE`) is
    /// currently held on this physical device.
    pub fn mode_held(&self) -> bool {
        self.mode || self.homepage
    }

    /// Recomputes axis layout after sibling nodes merge additional `EV_ABS` axes.
    pub fn refresh_layout(&mut self) {
        self.right_stick_layout = detect_right_stick_layout(&self.abs, self.info.has_right_stick);
    }

    /// Resolves this physical device's current state into a canonical Xbox 360 state,
    /// applying its `DeviceProfile` and the system's `dpad_as_left_stick` toggle.
    pub fn resolve(&self, profile: &DeviceProfile, dpad_as_left_stick: bool) -> CanonicalState {
        let (south, east) = if profile.swap_ab {
            (self.east, self.south)
        } else {
            (self.south, self.east)
        };
        let (north, west) = if profile.swap_xy {
            (self.west, self.north)
        } else {
            (self.north, self.west)
        };

        // Combine button D-pad and hat D-pad.
        let mut hx = 0i8;
        let mut hy = 0i8;
        if self.dpad_left {
            hx -= 1;
        }
        if self.dpad_right {
            hx += 1;
        }
        if self.dpad_up {
            hy -= 1;
        }
        if self.dpad_down {
            hy += 1;
        }
        if let Some(ax) = self.abs.get(&ABS_HAT0X) {
            hx = (hx + ax.value.signum() as i8).clamp(-1, 1);
        }
        if let Some(ay) = self.abs.get(&ABS_HAT0Y) {
            hy = (hy + ay.value.signum() as i8).clamp(-1, 1);
        }

        // Sticks & triggers (handling Standard, Xbox BLE BRAKE/GAS, and DirectInput Z/RZ right sticks).
        let (rx_code, ry_code, lt_code, rt_code) = match self.right_stick_layout {
            RightStickLayout::Standard => (ABS_RX, ABS_RY, Some(ABS_Z), Some(ABS_RZ)),
            RightStickLayout::BrakeGas => (ABS_Z, ABS_RZ, Some(ABS_BRAKE), Some(ABS_GAS)),
            RightStickLayout::ZrzNoAnalogTriggers => (ABS_Z, ABS_RZ, None, None),
        };
        let raw_lx = self.abs.get(&ABS_X).map_or(0.0, |a| a.centered_f32());
        let raw_ly = self.abs.get(&ABS_Y).map_or(0.0, |a| a.centered_f32());
        let raw_rx = self.abs.get(&rx_code).map_or(0.0, |a| a.centered_f32());
        let raw_ry = self.abs.get(&ry_code).map_or(0.0, |a| a.centered_f32());

        let (mut lx, mut ly) = apply_radial_deadzone(raw_lx, raw_ly, profile.deadzone_left);
        let (rx, ry) = apply_radial_deadzone(raw_rx, raw_ry, profile.deadzone_right);

        // System-wide D-Pad <-> Left Stick transform (for stickless handhelds).
        let (hat_x, hat_y) = if dpad_as_left_stick {
            if hx != 0 || hy != 0 {
                lx = if hx < 0 { -32767 } else if hx > 0 { 32767 } else { 0 };
                ly = if hy < 0 { -32767 } else if hy > 0 { 32767 } else { 0 };
            }
            (0, 0)
        } else {
            (hx, hy)
        };

        // Triggers: digital L2/R2 maps to 255; analog trigger preserves smooth 0..255.
        let lt_analog = lt_code.and_then(|c| self.abs.get(&c)).map_or(0, |a| a.ranged_u8());
        let rt_analog = rt_code.and_then(|c| self.abs.get(&c)).map_or(0, |a| a.ranged_u8());
        let lt = if self.l2_btn { 255 } else { lt_analog };
        let rt = if self.r2_btn { 255 } else { rt_analog };

        CanonicalState {
            south,
            east,
            north,
            west,
            l1: self.l1,
            r1: self.r1,
            select: self.select,
            start: self.start,
            mode: self.mode || self.homepage,
            l3: self.l3,
            r3: self.r3,
            hat_x,
            hat_y,
            lx,
            ly,
            rx,
            ry,
            lt,
            rt,
        }
    }
}

/// Aggregates all connected physical controllers + optional BT remote state into
/// active virtual slots `0..MAX_SLOTS`.
#[derive(Clone, Debug, Default)]
pub struct SlotRouter {
    devices: BTreeMap<String, PhysicalDeviceState>,
    remote_state: Option<CanonicalState>,
}

impl SlotRouter {
    pub fn upsert_device(&mut self, dev: PhysicalDeviceState) {
        self.devices.insert(dev.info.id.clone(), dev);
    }

    pub fn remove_device(&mut self, id: &str) -> Option<PhysicalDeviceState> {
        self.devices.remove(id)
    }

    pub fn device_mut(&mut self, id: &str) -> Option<&mut PhysicalDeviceState> {
        self.devices.get_mut(id)
    }

    pub fn set_remote_state(&mut self, state: Option<CanonicalState>) {
        self.remote_state = state;
    }

    pub fn device_infos(&self) -> Vec<PhysicalDeviceInfo> {
        let mut out: Vec<PhysicalDeviceInfo> = self.devices.values().map(|d| d.info.clone()).collect();
        // Built-in first, then external controllers alphabetically.
        out.sort_by_key(|d| (d.transport != Transport::Builtin, d.name.clone(), d.id.clone()));
        out
    }

    /// Physical device IDs currently assigned to `slot` (used to route `EV_FF` rumble).
    pub fn devices_in_slot(&self, slot: u8, cfg: &InputdConfig) -> Vec<String> {
        self.devices
            .values()
            .filter(|dev| {
                let prof = cfg.effective_profile(&dev.info.id, &dev.info.name);
                prof.slot_mode.target_slot() == Some(slot)
            })
            .map(|dev| dev.info.id.clone())
            .collect()
    }

    /// Computes active virtual slots and their merged canonical states.
    ///
    /// Slot 0 is present whenever at least one enabled controller (or BT remote) exists.
    /// Slots 1..3 are created dynamically only when a controller routes to them.
    pub fn compute_slots(&self, cfg: &InputdConfig) -> BTreeMap<u8, CanonicalState> {
        let mut slots: BTreeMap<u8, CanonicalState> = BTreeMap::new();
        for dev in self.devices.values() {
            let prof = cfg.effective_profile(&dev.info.id, &dev.info.name);
            let Some(slot) = prof.slot_mode.target_slot() else {
                continue;
            };
            if slot >= MAX_SLOTS {
                continue;
            }
            let state = dev.resolve(&prof, cfg.dpad_as_left_stick);
            slots.entry(slot).or_default().merge(&state);
        }
        if let Some(remote) = self.remote_state {
            slots.entry(0).or_default().merge(&remote);
        }
        slots
    }

    /// Computes active virtual slots while applying both the physical `FN` single/double-tap
    /// screenshot gesture filter and the Hold-`SELECT` virtual-FN filter to Player 1 (`slot0`).
    ///
    /// Physical `BTN_MODE` goes through `fn_filter` first; synthetic `mode_out` from
    /// Hold-`SELECT` (`select_filter`) is OR'd afterwards so no-FN devices pay zero extra delay.
    pub fn compute_slots_with_filters(
        &self,
        cfg: &InputdConfig,
        select_filter: &mut SelectHoldFilter,
        fn_filter: &mut FnTapFilter,
        bypass: bool,
        now: Instant,
    ) -> (BTreeMap<u8, CanonicalState>, SelectPreSync, FnTapOutput) {
        let mut slots: BTreeMap<u8, CanonicalState> = BTreeMap::new();
        let mut slot0_ids: Vec<&str> = Vec::new();
        let mut pre_sync = SelectPreSync::None;
        let mut fn_actions = FnTapOutput::default();
        let mut non_releasing_select = self.remote_state.is_some_and(|r| r.select);

        for dev in self.devices.values() {
            let prof = cfg.effective_profile(&dev.info.id, &dev.info.name);
            let Some(slot) = prof.slot_mode.target_slot() else {
                continue;
            };
            if slot >= MAX_SLOTS {
                continue;
            }
            let mut state = dev.resolve(&prof, cfg.dpad_as_left_stick);
            if slot == 0 {
                slot0_ids.push(&dev.info.id);
                // SelectHoldFilter sees raw state (including raw mode so SELECT+FN behaves cleanly).
                let sel_out = select_filter.update(&dev.info.id, &state, bypass, now);
                let fn_out = fn_filter.update(&dev.info.id, state.mode, bypass, now);
                state.select = sel_out.select_out;
                state.mode = fn_out.mode_out || sel_out.mode_out;
                fn_actions = fn_actions.merge(fn_out);
                if sel_out.select_out && sel_out.pre_sync != SelectPreSync::ReleaseSelectFirst {
                    non_releasing_select = true;
                }
                pre_sync = pre_sync.merge(sel_out.pre_sync);
            }
            slots.entry(slot).or_default().merge(&state);
        }
        select_filter.retain_devices(&slot0_ids);
        fn_filter.retain_devices(&slot0_ids);
        if let Some(remote) = self.remote_state {
            slots.entry(0).or_default().merge(&remote);
        }
        if matches!(pre_sync, SelectPreSync::ReleaseSelectFirst | SelectPreSync::TapSelectFirst)
            && non_releasing_select
        {
            pre_sync = SelectPreSync::None;
        }
        (slots, pre_sync, fn_actions)
    }

    /// Computes active virtual slots while applying the system-reserved Hold-`SELECT`
    /// virtual-FN filter to Player 1 (`slot0`) physical controllers.
    ///
    /// Slots `1..MAX_SLOTS` and BT remote inputs pass through untouched.
    pub fn compute_slots_filtered(
        &self,
        cfg: &InputdConfig,
        filter: &mut SelectHoldFilter,
        bypass: bool,
        now: Instant,
    ) -> (BTreeMap<u8, CanonicalState>, SelectPreSync) {
        let mut slots: BTreeMap<u8, CanonicalState> = BTreeMap::new();
        let mut slot0_ids: Vec<&str> = Vec::new();
        let mut pre_sync = SelectPreSync::None;
        let mut non_releasing_select = self.remote_state.is_some_and(|r| r.select);

        for dev in self.devices.values() {
            let prof = cfg.effective_profile(&dev.info.id, &dev.info.name);
            let Some(slot) = prof.slot_mode.target_slot() else {
                continue;
            };
            if slot >= MAX_SLOTS {
                continue;
            }
            let mut state = dev.resolve(&prof, cfg.dpad_as_left_stick);
            if slot == 0 {
                slot0_ids.push(&dev.info.id);
                let out = filter.update(&dev.info.id, &state, bypass, now);
                state.select = out.select_out;
                state.mode |= out.mode_out;
                if out.select_out && out.pre_sync != SelectPreSync::ReleaseSelectFirst {
                    non_releasing_select = true;
                }
                pre_sync = pre_sync.merge(out.pre_sync);
            }
            slots.entry(slot).or_default().merge(&state);
        }
        filter.retain_devices(&slot0_ids);
        if let Some(remote) = self.remote_state {
            slots.entry(0).or_default().merge(&remote);
        }
        if matches!(pre_sync, SelectPreSync::ReleaseSelectFirst | SelectPreSync::TapSelectFirst)
            && non_releasing_select
        {
            pre_sync = SelectPreSync::None;
        }
        (slots, pre_sync)
    }

    /// Computes active virtual slots with Layer 1 per-device hardware normalization,
    /// both `SelectHoldFilter` (Hold-`SELECT` virtual FN) and `FnTapFilter` (physical `FN`
    /// double-tap screenshot) on Player 1 (`slot0`) before remapping, and optional Layer 2
    /// (`AppInputProfile`) stacked across all active slots (`0..MAX_SLOTS`) after merge.
    ///
    /// When `active_profile` is `None` (e.g. `OverrideSuspendMode::All` while recording
    /// keys), outputs pure Layer 1 normalized states with `dpad_as_left_stick = false`.
    pub fn compute_slots_with_filters_and_profile(
        &self,
        cfg: &InputdConfig,
        active_profile: Option<&AppInputProfile>,
        select_filter: &mut SelectHoldFilter,
        fn_filter: &mut FnTapFilter,
        bypass: bool,
        now: Instant,
    ) -> (BTreeMap<u8, CanonicalState>, SelectPreSync, FnTapOutput) {
        let mut slots: BTreeMap<u8, CanonicalState> = BTreeMap::new();
        let mut slot0_ids: Vec<&str> = Vec::new();
        let mut pre_sync = SelectPreSync::None;
        let mut fn_actions = FnTapOutput::default();
        let mut non_releasing_select = self.remote_state.is_some_and(|r| r.select);

        for dev in self.devices.values() {
            let prof = cfg.effective_profile(&dev.info.id, &dev.info.name);
            let Some(slot) = prof.slot_mode.target_slot() else {
                continue;
            };
            if slot >= MAX_SLOTS {
                continue;
            }
            // D-Pad -> Left Stick is handled post-remap inside `apply_app_profile`.
            let mut state = dev.resolve(&prof, false);
            if slot == 0 {
                slot0_ids.push(&dev.info.id);
                let sel_out = select_filter.update(&dev.info.id, &state, bypass, now);
                let fn_out = fn_filter.update(&dev.info.id, state.mode, bypass, now);
                state.select = sel_out.select_out;
                state.mode = fn_out.mode_out || sel_out.mode_out;
                fn_actions = fn_actions.merge(fn_out);
                if sel_out.select_out && sel_out.pre_sync != SelectPreSync::ReleaseSelectFirst {
                    non_releasing_select = true;
                }
                pre_sync = pre_sync.merge(sel_out.pre_sync);
            }
            slots.entry(slot).or_default().merge(&state);
        }
        select_filter.retain_devices(&slot0_ids);
        fn_filter.retain_devices(&slot0_ids);
        if let Some(remote) = self.remote_state {
            slots.entry(0).or_default().merge(&remote);
        }
        if matches!(pre_sync, SelectPreSync::ReleaseSelectFirst | SelectPreSync::TapSelectFirst)
            && non_releasing_select
        {
            pre_sync = SelectPreSync::None;
        }
        if let Some(profile) = active_profile {
            for state in slots.values_mut() {
                *state = state.apply_app_profile(profile);
            }
        }
        (slots, pre_sync, fn_actions)
    }

    /// Computes active virtual slots with Layer 1 per-device hardware normalization,
    /// `SelectHoldFilter` on physical `Select` before remapping, and optional Layer 2
    /// (`AppInputProfile`) stacked across all active slots (`0..MAX_SLOTS`) after merge.
    ///
    /// When `active_profile` is `None` (e.g. `OverrideSuspendMode::All` while recording
    /// keys), outputs pure Layer 1 normalized states with `dpad_as_left_stick = false`.
    pub fn compute_slots_filtered_with_profile(
        &self,
        cfg: &InputdConfig,
        active_profile: Option<&AppInputProfile>,
        filter: &mut SelectHoldFilter,
        bypass: bool,
        now: Instant,
    ) -> (BTreeMap<u8, CanonicalState>, SelectPreSync) {
        let mut slots: BTreeMap<u8, CanonicalState> = BTreeMap::new();
        let mut slot0_ids: Vec<&str> = Vec::new();
        let mut pre_sync = SelectPreSync::None;
        let mut non_releasing_select = self.remote_state.is_some_and(|r| r.select);

        for dev in self.devices.values() {
            let prof = cfg.effective_profile(&dev.info.id, &dev.info.name);
            let Some(slot) = prof.slot_mode.target_slot() else {
                continue;
            };
            if slot >= MAX_SLOTS {
                continue;
            }
            // D-Pad -> Left Stick is handled post-remap inside `apply_app_profile`.
            let mut state = dev.resolve(&prof, false);
            if slot == 0 {
                slot0_ids.push(&dev.info.id);
                let out = filter.update(&dev.info.id, &state, bypass, now);
                state.select = out.select_out;
                state.mode |= out.mode_out;
                if out.select_out && out.pre_sync != SelectPreSync::ReleaseSelectFirst {
                    non_releasing_select = true;
                }
                pre_sync = pre_sync.merge(out.pre_sync);
            }
            slots.entry(slot).or_default().merge(&state);
        }
        filter.retain_devices(&slot0_ids);
        if let Some(remote) = self.remote_state {
            slots.entry(0).or_default().merge(&remote);
        }
        if matches!(pre_sync, SelectPreSync::ReleaseSelectFirst | SelectPreSync::TapSelectFirst)
            && non_releasing_select
        {
            pre_sync = SelectPreSync::None;
        }
        if let Some(profile) = active_profile {
            for state in slots.values_mut() {
                *state = state.apply_app_profile(profile);
            }
        }
        (slots, pre_sync)
    }

    /// Whether the built-in handheld controller lacks physical analog sticks.
    pub fn builtin_is_stickless(&self) -> bool {
        self.devices
            .get("builtin")
            .is_some_and(|d| !d.info.has_sticks)
    }

    /// Whether any connected device exposes extended function keys / slide switch.
    pub fn has_extra_controls(&self) -> bool {
        self.devices
            .values()
            .any(|d| d.info.has_f1 || d.info.has_f2 || d.info.has_fn_switch)
    }

    /// Current physical FN slide-switch position if the handheld has one.
    pub fn fn_switch_state(&self) -> Option<bool> {
        self.devices.values().find_map(|d| d.fn_switch_state())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::config::SlotMode;

    fn mk_info(id: &str, name: &str, transport: Transport, bustype: u16, vendor: u16, product: u16) -> PhysicalDeviceInfo {
        PhysicalDeviceInfo {
            id: id.into(),
            name: name.into(),
            transport,
            bustype,
            vendor,
            product,
            version: 0x0100,
            has_sticks: true,
            has_right_stick: true,
            has_dpad: true,
            has_rumble: true,
            has_f1: false,
            has_f2: false,
            has_fn_switch: false,
            connected: true,
        }
    }

    fn dual_stick_abs() -> BTreeMap<u16, AbsAxis> {
        let mut m = BTreeMap::new();
        for code in [ABS_X, ABS_Y, ABS_RX, ABS_RY] {
            m.insert(code, AbsAxis { value: 0, min: -32768, max: 32767, flat: 128 });
        }
        m
    }

    #[test]
    fn groups_builtin_bluetooth_and_usb_siblings_cleanly() {
        assert_eq!(
            classify_physical_group(BUS_HOST, 0x484b, 0x14df, "H700 Gamepad", "", None),
            ("builtin".into(), Transport::Builtin)
        );
        assert_eq!(
            classify_physical_group(BUS_USB, RG351V_OSHPB_VENDOR, RG351V_OSHPB_PRODUCT, "Anbernic RG351V Gamepad", "", None),
            ("builtin".into(), Transport::Builtin)
        );
        assert_eq!(
            classify_physical_group(BUS_HOST, 0x0001, 0x4040, "TRIMUI Brick Pro FN Switch", "", None),
            ("builtin".into(), Transport::Builtin)
        );
        // Same Bluetooth MAC merges gamepad + Consumer Control node into one group!
        let g1 = classify_physical_group(BUS_BLUETOOTH, 0x1949, 0x0402, "ipega PG-SWP097A", "aa:bb:cc:dd:ee:ff", None);
        let g2 = classify_physical_group(BUS_BLUETOOTH, 0x1949, 0x0402, "ipega PG-SWP097A Consumer Control", "AA:BB:CC:DD:EE:FF", None);
        assert_eq!(g1, g2);
        assert_eq!(g1.0, "bt:AA:BB:CC:DD:EE:FF");
    }

    #[test]
    fn brick_pro_homepage_and_extra_keys_normalize_without_shifting_buttons() {
        let mut info = mk_info("builtin", "TRIMUI Brick Pro Gamepad", Transport::Builtin, BUS_HOST, 0x0001, 0x4040);
        info.has_f1 = true;
        info.has_f2 = true;
        info.has_fn_switch = true;
        let mut dev = PhysicalDeviceState::new(info, dual_stick_abs());
        dev.seed_fn_switch(false);

        // KEY_HOMEPAGE maps to canonical Home (`mode`), never shifts South/East/North/West.
        dev.apply_event(EV_KEY, KEY_HOMEPAGE, 1);
        dev.apply_event(EV_KEY, BTN_SOUTH, 1);
        dev.apply_event(EV_KEY, BTN_DPAD_UP, 1);
        let (f1_evt, f1_name) = dev.apply_event(EV_KEY, BTN_TRIGGER_HAPPY1, 1);
        assert_eq!(f1_evt, Some(ExtEvent::F1Pressed));
        assert_eq!(f1_name, Some("f1"));
        let (sw_evt, sw_name) = dev.apply_event(EV_SW, SW_KEYPAD_SLIDE, 1);
        assert_eq!(sw_evt, Some(ExtEvent::FnSwitchChanged(true)));
        assert_eq!(sw_name, Some("fn_switch"));

        let st = dev.resolve(&DeviceProfile::default(), false);
        assert!(st.mode);
        assert!(st.south);
        assert_eq!(st.hat_y, -1);
    }

    #[test]
    fn ipega_switch_bt_swap_xy_and_consumer_homepage() {
        let info = mk_info("bt:11:22:33:44:55:66", "ipega PG-SWP097A", Transport::Bluetooth, BUS_BLUETOOTH, 0x1949, 0x0402);
        let mut dev = PhysicalDeviceState::new(info, dual_stick_abs());
        dev.apply_event(EV_KEY, BTN_NORTH, 1);
        dev.apply_event(EV_KEY, KEY_HOMEPAGE, 1);

        let prof = DeviceProfile {
            id: "bt:11:22:33:44:55:66".into(),
            swap_xy: true,
            ..DeviceProfile::default()
        };
        let st = dev.resolve(&prof, false);
        assert!(st.west && !st.north, "swap_xy exchanges north and west");
        assert!(st.mode, "Consumer Control KEY_HOMEPAGE becomes canonical Home");
    }

    #[test]
    fn xpad_xy_quirk_normalizes_xbox_controller_to_compass() {
        let info = mk_info("usb:045e:028e:1-1", "Microsoft X-Box 360 pad", Transport::Usb, BUS_USB, 0x045e, 0x028e);
        let mut dev = PhysicalDeviceState::new(info, dual_stick_abs());
        assert!(dev.xpad_xy_quirk);
        // Linux xpad emits BTN_NORTH (0x133 = BTN_X) for physical West (X), BTN_WEST (0x134 = BTN_Y) for physical North (Y).
        dev.apply_event(EV_KEY, BTN_NORTH, 1);
        let st = dev.resolve(&DeviceProfile::default(), false);
        assert!(st.west && !st.north);
    }

    #[test]
    fn xbox_ble_brake_gas_and_z_rz_right_stick() {
        let mut abs = BTreeMap::new();
        for code in [ABS_X, ABS_Y, ABS_Z, ABS_RZ] {
            abs.insert(code, AbsAxis { value: 32768, min: 0, max: 65535, flat: 4096 });
        }
        for code in [ABS_BRAKE, ABS_GAS] {
            abs.insert(code, AbsAxis { value: 0, min: 0, max: 1023, flat: 0 });
        }
        let info = mk_info("bt:AA:BB:CC:11:22:33", "Xbox Wireless Controller", Transport::Bluetooth, BUS_BLUETOOTH, 0x045e, 0x02fd);
        let mut dev = PhysicalDeviceState::new(info, abs);
        assert_eq!(dev.right_stick_layout, RightStickLayout::BrakeGas);
        dev.apply_event(EV_ABS, ABS_Z, 65535);
        dev.apply_event(EV_ABS, ABS_GAS, 1023);
        let st = dev.resolve(&DeviceProfile::default(), false);
        assert_eq!(st.rx, 32767);
        assert_eq!(st.rt, 255);
    }

    #[test]
    fn stickless_dpad_as_left_stick_and_slot_routing_with_disconnect_zeroing() {
        let mut h700_info = mk_info("builtin", "H700 Gamepad", Transport::Builtin, BUS_HOST, 0x484b, 0x14df);
        h700_info.has_sticks = false;
        h700_info.has_right_stick = false;
        let mut h700 = PhysicalDeviceState::new(h700_info, BTreeMap::new());
        h700.apply_event(EV_KEY, BTN_DPAD_RIGHT, 1);
        h700.apply_event(EV_KEY, BTN_TL2, 1);

        let bt_info = mk_info("bt:DE:AD:BE:EF:00:01", "8BitDo Pro 2", Transport::Bluetooth, BUS_BLUETOOTH, 0x2dc8, 0x6003);
        let mut bt = PhysicalDeviceState::new(bt_info, dual_stick_abs());
        bt.apply_event(EV_KEY, BTN_EAST, 1);

        let mut router = SlotRouter::default();
        router.upsert_device(h700);
        router.upsert_device(bt);
        assert!(router.builtin_is_stickless());

        let mut cfg = InputdConfig { dpad_as_left_stick: true, ..InputdConfig::default() };
        // Default MirrorP1 merges both onto slot 0, with D-pad driving left stick.
        let slots = router.compute_slots(&cfg);
        assert_eq!(slots.len(), 1);
        let p1 = slots[&0];
        assert_eq!(p1.lx, 32767);
        assert_eq!(p1.hat_x, 0);
        assert_eq!(p1.lt, 255);
        assert!(p1.east);

        // Assign BT controller to Player 2 (`Slot(1)`): creates slot 1 cleanly.
        cfg.upsert_profile(DeviceProfile {
            id: "bt:DE:AD:BE:EF:00:01".into(),
            slot_mode: SlotMode::Slot(1),
            ..DeviceProfile::default()
        });
        let slots = router.compute_slots(&cfg);
        assert_eq!(slots.len(), 2);
        assert!(!slots[&0].east);
        assert!(slots[&1].east);

        // Disconnecting BT controller immediately removes slot 1 with zero stuck keys.
        router.remove_device("bt:DE:AD:BE:EF:00:01");
        let slots = router.compute_slots(&cfg);
        assert_eq!(slots.len(), 1);
        assert!(!slots.contains_key(&1));
    }

    #[test]
    fn seed_keys_preserves_held_select_without_spurious_ext_events() {
        let mut dev = PhysicalDeviceState::new(
            PhysicalDeviceInfo {
                id: "builtin".into(),
                name: "r36s_Gamepad".into(),
                transport: Transport::Builtin,
                bustype: BUS_HOST,
                vendor: 0,
                product: 0,
                version: 0,
                has_sticks: true,
                has_right_stick: true,
                has_dpad: true,
                has_rumble: false,
                has_f1: true,
                has_f2: false,
                has_fn_switch: false,
                connected: true,
            },
            BTreeMap::new(),
        );
        // Holding SELECT (and F1) before open seeds pressed state immediately without emitting F1 edge action.
        dev.seed_keys(&[BTN_SELECT, BTN_TRIGGER_HAPPY1]);
        let mut router = SlotRouter::default();
        router.upsert_device(dev);
        let cfg = InputdConfig::default();
        let slots = router.compute_slots(&cfg);
        assert!(slots[&0].select, "held SELECT must be immediately active for boot escape");

        // Releasing SELECT clears it cleanly.
        router.device_mut("builtin").unwrap().apply_event(EV_KEY, BTN_SELECT, 0);
        assert!(!router.compute_slots(&cfg)[&0].select);
    }

    #[test]
    fn z_rz_right_stick_without_brake_gas_maps_right_stick_and_keeps_triggers_zero() {
        // Logitech Dual Action / DirectInput USB pad: ABS_X/Y + centered ABS_Z/RZ (0..255),
        // digital BTN_TL2/BTN_TR2 triggers, NO ABS_RX/RY and NO ABS_BRAKE/GAS.
        let mut abs = BTreeMap::new();
        abs.insert(ABS_X, AbsAxis { value: 128, min: 0, max: 255, flat: 15 });
        abs.insert(ABS_Y, AbsAxis { value: 128, min: 0, max: 255, flat: 15 });
        abs.insert(ABS_Z, AbsAxis { value: 128, min: 0, max: 255, flat: 15 });
        abs.insert(ABS_RZ, AbsAxis { value: 128, min: 0, max: 255, flat: 15 });
        let mut dev = PhysicalDeviceState::new(
            PhysicalDeviceInfo {
                id: "usb:046d:c216:1-1".into(),
                name: "Logitech Logitech Dual Action".into(),
                transport: Transport::Usb,
                bustype: BUS_USB,
                vendor: 0x046d,
                product: 0xc216,
                version: 0x0110,
                has_sticks: true,
                has_right_stick: true,
                has_dpad: true,
                has_rumble: false,
                has_f1: false,
                has_f2: false,
                has_fn_switch: false,
                connected: true,
            },
            abs,
        );
        assert_eq!(dev.right_stick_layout, RightStickLayout::ZrzNoAnalogTriggers);

        let prof = DeviceProfile::default_for(&dev.info.id, &dev.info.name);
        // At rest (128/255), right stick is centered and triggers are 0 (NOT half-pressed ~128!).
        let rest = dev.resolve(&prof, false);
        assert_eq!((rest.rx, rest.ry), (0, 0));
        assert_eq!((rest.lt, rest.rt), (0, 0));

        // Moving ABS_Z/ABS_RZ drives canonical right stick; digital BTN_TL2/BTN_TR2 drive LT/RT.
        dev.apply_event(EV_ABS, ABS_Z, 255);
        dev.apply_event(EV_ABS, ABS_RZ, 128);
        dev.apply_event(EV_KEY, BTN_TL2, 1);
        let moved_x = dev.resolve(&prof, false);
        assert_eq!(moved_x.rx, 32767);
        assert_eq!(moved_x.ry, 0);
        assert_eq!(moved_x.lt, 255);
        assert_eq!(moved_x.rt, 0);

        dev.apply_event(EV_ABS, ABS_Z, 128);
        dev.apply_event(EV_ABS, ABS_RZ, 0);
        let moved_y = dev.resolve(&prof, false);
        assert_eq!(moved_y.rx, 0);
        assert_eq!(moved_y.ry, -32767);
    }

    #[test]
    fn syn_dropped_resync_clears_stuck_buttons_and_axes() {
        let mut abs = BTreeMap::new();
        abs.insert(ABS_X, AbsAxis { value: 0, min: -32768, max: 32767, flat: 128 });
        abs.insert(ABS_Y, AbsAxis { value: 0, min: -32768, max: 32767, flat: 128 });
        let mut dev = PhysicalDeviceState::new(
            mk_info("builtin", "r36s_Gamepad", Transport::Builtin, BUS_HOST, 0, 0),
            abs,
        );
        dev.apply_event(EV_KEY, BTN_SOUTH, 1);
        dev.apply_event(EV_ABS, ABS_X, 32767);
        let held = dev.resolve(&DeviceProfile::default(), false);
        assert!(held.south);
        assert_eq!(held.lx, 32767);

        // Simulate SYN_DROPPED resynchronization after physical button & stick returned to rest
        // while BTN_START is now held.
        dev.reset_buttons();
        dev.seed_keys(&[BTN_START]);
        dev.resync_abs(ABS_X, 0);
        let recovered = dev.resolve(&DeviceProfile::default(), false);
        assert!(!recovered.south, "dropped release must not leave south stuck");
        assert!(recovered.start, "currently held button must be preserved");
        assert_eq!(recovered.lx, 0, "dropped axis return must recenter stick");
    }

    #[test]
    fn apply_app_profile_stacks_on_hardware_normalization_and_preserves_analog_and_fn() {
        // Layer 1: hardware-inverted builtin pad (swap_ab = true fixes inverted hardware to standard).
        let mut dev = PhysicalDeviceState::new(
            mk_info("builtin", "r36s_Gamepad", Transport::Builtin, BUS_HOST, 0, 0),
            BTreeMap::new(),
        );
        // Press physical BTN_SOUTH; hardware swap_ab turns it into canonical East (A).
        dev.apply_event(EV_KEY, BTN_SOUTH, 1);
        dev.apply_event(EV_KEY, BTN_MODE, 1);

        let mut cfg = InputdConfig::default();
        let mut hw = DeviceProfile::default_for("builtin", "r36s_Gamepad");
        hw.swap_ab = true;
        cfg.upsert_profile(hw);

        let mut router = SlotRouter::default();
        router.upsert_device(dev);

        // Layer 2: player profile also swaps A/B -> double stack lands back on BTN_SOUTH (B),
        // while FN (`mode`) is permanently untouched.
        let mut player = AppInputProfile::default();
        player.toggle_swap_ab();
        let mut filter = SelectHoldFilter::default();
        let (slots, _) = router.compute_slots_filtered_with_profile(
            &cfg,
            Some(&player),
            &mut filter,
            true,
            Instant::now(),
        );
        let s0 = slots[&0];
        assert!(s0.south && !s0.east, "Layer 1 + Layer 2 swap_ab stack independently");
        assert!(s0.mode, "FN/mode must never be remapped");

        // Analog triggers preserve 0..255 fidelity across L2<->R2 swap and digital cross-maps.
        let analog = CanonicalState { lt: 180, rt: 64, l1: true, mode: true, ..CanonicalState::default() };
        let mut p2 = AppInputProfile::default();
        p2.set_binding(GameButton::L2, ButtonBinding::Source(GameButton::R2));
        p2.set_binding(GameButton::R2, ButtonBinding::Source(GameButton::L2));
        p2.set_binding(GameButton::A, ButtonBinding::Source(GameButton::L2));
        p2.set_binding(GameButton::L1, ButtonBinding::Unbound);
        let out = analog.apply_app_profile(&p2);
        assert_eq!(out.lt, 64);
        assert_eq!(out.rt, 180);
        assert!(out.east, "lt=180 >= 128 activates digital target A");
        assert!(!out.l1, "Unbound suppresses target L1");
        assert!(out.mode, "FN stays active");
    }

    #[test]
    fn apply_app_profile_dpad_as_left_stick_runs_after_dpad_remap() {
        let base = CanonicalState { l1: true, ..CanonicalState::default() };
        let mut prof = AppInputProfile::default();
        prof.set_binding(GameButton::Up, ButtonBinding::Source(GameButton::L1));
        prof.dpad_as_left_stick = Some(true);
        let out = base.apply_app_profile(&prof);
        assert_eq!((out.hat_x, out.hat_y), (0, 0));
        assert_eq!((out.lx, out.ly), (0, -32767));
    }

    #[test]
    fn select_pre_sync_releases_select_derived_hat_stick_trigger_and_button() {
        // 1. D-pad Up bound to physical SELECT -> ReleaseSelectFirst clears hat_y
        //    so a subsequent SELECT+companion press delivers a clean rising edge.
        let mut up_prof = AppInputProfile::default();
        up_prof.set_binding(GameButton::Up, ButtonBinding::Source(GameButton::Select));
        up_prof.set_binding(GameButton::Select, ButtonBinding::Unbound);
        let held_up = CanonicalState { hat_y: -1, hat_x: 1, ..CanonicalState::default() };
        let rel_up = CanonicalState::select_pre_sync_reports(
            held_up,
            SelectPreSync::ReleaseSelectFirst,
            Some(&up_prof),
        );
        assert_eq!(rel_up.len(), 1);
        assert_eq!(rel_up[0].hat_y, 0, "SELECT-derived hat_y must release");
        assert_eq!(rel_up[0].hat_x, 1, "unrelated hat_x must stay intact");

        // Opposing held hat_y (+1) is NOT clobbered when SELECT maps to Up (-1).
        let held_down = CanonicalState { hat_y: 1, ..CanonicalState::default() };
        let rel_down = CanonicalState::select_pre_sync_reports(
            held_down,
            SelectPreSync::ReleaseSelectFirst,
            Some(&up_prof),
        );
        assert_eq!(rel_down[0].hat_y, 1);

        // 2. D-pad Left bound to physical SELECT with dpad_as_left_stick -> clears lx.
        let mut stick_prof = AppInputProfile::default();
        stick_prof.set_binding(GameButton::Left, ButtonBinding::Source(GameButton::Select));
        stick_prof.set_binding(GameButton::Select, ButtonBinding::Unbound);
        stick_prof.dpad_as_left_stick = Some(true);
        let held_stick = CanonicalState { lx: -32767, ly: 16000, ..CanonicalState::default() };
        let rel_stick = CanonicalState::select_pre_sync_reports(
            held_stick,
            SelectPreSync::ReleaseSelectFirst,
            Some(&stick_prof),
        );
        assert_eq!(rel_stick[0].lx, 0, "SELECT-derived left-stick lx must release");
        assert_eq!(rel_stick[0].ly, 16000, "unrelated left-stick ly must stay intact");

        // 3. TapSelectFirst pulses the remapped output and restores base.
        let tap = CanonicalState::select_pre_sync_reports(
            CanonicalState::default(),
            SelectPreSync::TapSelectFirst,
            Some(&stick_prof),
        );
        assert_eq!(tap.len(), 2);
        assert_eq!(tap[0].lx, -32767);
        assert_eq!(tap[1].lx, 0);
    }
}
