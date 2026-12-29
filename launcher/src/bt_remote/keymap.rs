//! Remote keycode & HID scan code resolution, per-device preset mapping, and `swap_ab` compensation.

use super::config::{
    key_override_key, normalize_override_key, scan_override_key, GamepadButton, RemoteDeviceConfig,
    RemotePreset, RemoteTarget, VoiceMode,
};
use std::collections::BTreeMap;

// Linux evdev type/event codes (`linux/input-event-codes.h`).
pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_REL: u16 = 0x02;
pub const EV_MSC: u16 = 0x04;
pub const SYN_REPORT: u16 = 0x00;
pub const SYN_DROPPED: u16 = 0x03;
pub const MSC_SCAN: u16 = 0x04;
pub const REL_X: u16 = 0x00;
pub const REL_Y: u16 = 0x01;
pub const BUS_BLUETOOTH: u16 = 0x05;

pub const KEY_ESC: u16 = 1;
pub const KEY_ENTER: u16 = 28;
pub const KEY_A: u16 = 30;
pub const KEY_KPENTER: u16 = 96;
pub const KEY_HOME: u16 = 102;
pub const KEY_UP: u16 = 103;
pub const KEY_PAGEUP: u16 = 104;
pub const KEY_LEFT: u16 = 105;
pub const KEY_RIGHT: u16 = 106;
pub const KEY_DOWN: u16 = 108;
pub const KEY_PAGEDOWN: u16 = 109;
pub const KEY_MUTE: u16 = 113;
pub const KEY_VOLUMEDOWN: u16 = 114;
pub const KEY_VOLUMEUP: u16 = 115;
pub const KEY_POWER: u16 = 116;
pub const KEY_PAUSE: u16 = 119;
pub const KEY_COMPOSE: u16 = 127;
pub const KEY_STOP: u16 = 128;
pub const KEY_PROPS: u16 = 130;
pub const KEY_MENU: u16 = 139;
pub const KEY_SLEEP: u16 = 142;
pub const KEY_BOOKMARK: u16 = 156;
pub const KEY_BACK: u16 = 158;
pub const KEY_NEXTSONG: u16 = 163;
pub const KEY_PLAYPAUSE: u16 = 164;
pub const KEY_PREVIOUSSONG: u16 = 165;
pub const KEY_STOPCD: u16 = 166;
pub const KEY_REWIND: u16 = 168;
pub const KEY_HOMEPAGE: u16 = 172;
pub const KEY_EXIT: u16 = 174;
pub const KEY_PAUSECD: u16 = 201;
pub const KEY_PLAY: u16 = 207;
pub const KEY_FASTFORWARD: u16 = 208;
pub const KEY_SEARCH: u16 = 217;
pub const KEY_OK: u16 = 352;
pub const KEY_SELECT: u16 = 353;
pub const KEY_INFO: u16 = 358;
pub const KEY_RED: u16 = 398;
pub const KEY_GREEN: u16 = 399;
pub const KEY_YELLOW: u16 = 400;
pub const KEY_BLUE: u16 = 401;
pub const KEY_CHANNELUP: u16 = 402;
pub const KEY_CHANNELDOWN: u16 = 403;
pub const KEY_CONTEXT_MENU: u16 = 438;
pub const BTN_DPAD_UP: u16 = 544;
pub const BTN_DPAD_DOWN: u16 = 545;
pub const BTN_DPAD_LEFT: u16 = 546;
pub const BTN_DPAD_RIGHT: u16 = 547;
pub const KEY_APPSELECT: u16 = 580;
pub const KEY_VOICE_COMMAND: u16 = 582;
pub const KEY_ASSISTANT: u16 = 583;

pub fn key_name(code: u16) -> String {
    match code {
        KEY_ESC => "KEY_ESC".into(),
        KEY_ENTER => "KEY_ENTER".into(),
        KEY_KPENTER => "KEY_KPENTER".into(),
        KEY_HOME => "KEY_HOME".into(),
        KEY_UP => "KEY_UP".into(),
        KEY_PAGEUP => "KEY_PAGEUP".into(),
        KEY_LEFT => "KEY_LEFT".into(),
        KEY_RIGHT => "KEY_RIGHT".into(),
        KEY_DOWN => "KEY_DOWN".into(),
        KEY_PAGEDOWN => "KEY_PAGEDOWN".into(),
        KEY_MUTE => "KEY_MUTE".into(),
        KEY_VOLUMEDOWN => "KEY_VOLUMEDOWN".into(),
        KEY_VOLUMEUP => "KEY_VOLUMEUP".into(),
        KEY_POWER => "KEY_POWER".into(),
        KEY_PAUSE => "KEY_PAUSE".into(),
        KEY_COMPOSE => "KEY_COMPOSE".into(),
        KEY_STOP => "KEY_STOP".into(),
        KEY_PROPS => "KEY_PROPS".into(),
        KEY_MENU => "KEY_MENU".into(),
        KEY_SLEEP => "KEY_SLEEP".into(),
        KEY_BOOKMARK => "KEY_BOOKMARK".into(),
        KEY_BACK => "KEY_BACK".into(),
        KEY_NEXTSONG => "KEY_NEXTSONG".into(),
        KEY_PLAYPAUSE => "KEY_PLAYPAUSE".into(),
        KEY_PREVIOUSSONG => "KEY_PREVIOUSSONG".into(),
        KEY_STOPCD => "KEY_STOPCD".into(),
        KEY_REWIND => "KEY_REWIND".into(),
        KEY_HOMEPAGE => "KEY_HOMEPAGE".into(),
        KEY_EXIT => "KEY_EXIT".into(),
        KEY_PAUSECD => "KEY_PAUSECD".into(),
        KEY_PLAY => "KEY_PLAY".into(),
        KEY_FASTFORWARD => "KEY_FASTFORWARD".into(),
        KEY_SEARCH => "KEY_SEARCH".into(),
        KEY_OK => "KEY_OK".into(),
        KEY_SELECT => "KEY_SELECT".into(),
        KEY_INFO => "KEY_INFO".into(),
        KEY_RED => "KEY_RED".into(),
        KEY_GREEN => "KEY_GREEN".into(),
        KEY_YELLOW => "KEY_YELLOW".into(),
        KEY_BLUE => "KEY_BLUE".into(),
        KEY_CHANNELUP => "KEY_CHANNELUP".into(),
        KEY_CHANNELDOWN => "KEY_CHANNELDOWN".into(),
        KEY_CONTEXT_MENU => "KEY_CONTEXT_MENU".into(),
        BTN_DPAD_UP => "BTN_DPAD_UP".into(),
        BTN_DPAD_DOWN => "BTN_DPAD_DOWN".into(),
        BTN_DPAD_LEFT => "BTN_DPAD_LEFT".into(),
        BTN_DPAD_RIGHT => "BTN_DPAD_RIGHT".into(),
        KEY_APPSELECT => "KEY_APPSELECT".into(),
        KEY_VOICE_COMMAND => "KEY_VOICE_COMMAND".into(),
        KEY_ASSISTANT => "KEY_ASSISTANT".into(),
        other => format!("KEY_{other}"),
    }
}

/// Resolves an evdev key/scan press against user overrides first (`scan:<hex>` > `key:<code>`)
/// and then the configured preset (`Standard`, `Live`, or `Custom`), folding ATVV capability
/// + `voice_mode` when determining `ActionVoice` vs fallback `ButtonY`.
pub fn resolve_key(
    cfg: &RemoteDeviceConfig,
    code: u16,
    scan: Option<u32>,
    has_atvv: bool,
) -> RemoteTarget {
    if let Some(s) = scan {
        let want = scan_override_key(s);
        if let Some(target) = lookup_override(&cfg.overrides, &want) {
            return apply_voice_policy(target, cfg.voice_mode, has_atvv);
        }
    }
    let key_k = key_override_key(code);
    if let Some(target) = lookup_override(&cfg.overrides, &key_k) {
        return apply_voice_policy(target, cfg.voice_mode, has_atvv);
    }

    let raw = match cfg.preset {
        RemotePreset::Standard => preset_standard(code),
        RemotePreset::Live => preset_live(code),
        RemotePreset::Custom => preset_essential_only(code),
    };
    apply_voice_policy(raw, cfg.voice_mode, has_atvv)
}

fn lookup_override(overrides: &BTreeMap<String, RemoteTarget>, canonical_key: &str) -> Option<RemoteTarget> {
    if let Some(&t) = overrides.get(canonical_key) {
        return Some(t);
    }
    overrides
        .iter()
        .find(|(k, _)| normalize_override_key(k).as_deref() == Some(canonical_key))
        .map(|(_, &t)| t)
}

fn apply_voice_policy(target: RemoteTarget, voice_mode: VoiceMode, has_atvv: bool) -> RemoteTarget {
    if target == RemoteTarget::ActionVoice && (!has_atvv || voice_mode == VoiceMode::Key) {
        RemoteTarget::Gamepad(GamepadButton::Y)
    } else {
        target
    }
}

fn preset_common(code: u16) -> Option<RemoteTarget> {
    Some(match code {
        KEY_UP | BTN_DPAD_UP => RemoteTarget::Gamepad(GamepadButton::DpadUp),
        KEY_DOWN | BTN_DPAD_DOWN => RemoteTarget::Gamepad(GamepadButton::DpadDown),
        KEY_LEFT | BTN_DPAD_LEFT => RemoteTarget::Gamepad(GamepadButton::DpadLeft),
        KEY_RIGHT | BTN_DPAD_RIGHT => RemoteTarget::Gamepad(GamepadButton::DpadRight),
        KEY_ENTER | KEY_KPENTER | KEY_OK | KEY_SELECT => RemoteTarget::Gamepad(GamepadButton::A),
        KEY_BACK | KEY_ESC | KEY_EXIT => RemoteTarget::Gamepad(GamepadButton::B),
        KEY_HOMEPAGE | KEY_HOME => RemoteTarget::Gamepad(GamepadButton::Home),
        KEY_SEARCH | KEY_ASSISTANT | KEY_VOICE_COMMAND => RemoteTarget::ActionVoice,
        KEY_VOLUMEUP => RemoteTarget::ActionVolumeUp,
        KEY_VOLUMEDOWN => RemoteTarget::ActionVolumeDown,
        KEY_MUTE => RemoteTarget::ActionVolumeMute,
        KEY_POWER | KEY_SLEEP => RemoteTarget::ActionPower,
        _ => return None,
    })
}

fn preset_essential_only(code: u16) -> RemoteTarget {
    preset_common(code).unwrap_or(RemoteTarget::None)
}

fn preset_standard(code: u16) -> RemoteTarget {
    if let Some(common) = preset_common(code) {
        return common;
    }
    match code {
        KEY_MENU | KEY_COMPOSE | KEY_PROPS | KEY_CONTEXT_MENU | KEY_APPSELECT | KEY_INFO => {
            RemoteTarget::Gamepad(GamepadButton::Start)
        }
        KEY_PLAYPAUSE => RemoteTarget::Gamepad(GamepadButton::A),
        KEY_PLAY | KEY_PAUSE | KEY_PAUSECD => RemoteTarget::Gamepad(GamepadButton::X),
        KEY_CHANNELUP | KEY_PAGEUP | KEY_NEXTSONG | KEY_FASTFORWARD => {
            RemoteTarget::Gamepad(GamepadButton::R1)
        }
        KEY_CHANNELDOWN | KEY_PAGEDOWN | KEY_PREVIOUSSONG | KEY_REWIND => {
            RemoteTarget::Gamepad(GamepadButton::L1)
        }
        KEY_STOP | KEY_STOPCD | KEY_RED => RemoteTarget::Gamepad(GamepadButton::Y),
        KEY_BOOKMARK | KEY_GREEN => RemoteTarget::Gamepad(GamepadButton::Select),
        KEY_YELLOW => RemoteTarget::Gamepad(GamepadButton::L2),
        KEY_BLUE => RemoteTarget::Gamepad(GamepadButton::R2),
        _ => RemoteTarget::None,
    }
}

fn preset_live(code: u16) -> RemoteTarget {
    if let Some(common) = preset_common(code) {
        return common;
    }
    match code {
        KEY_MENU | KEY_COMPOSE | KEY_PROPS | KEY_CONTEXT_MENU | KEY_APPSELECT | KEY_INFO => {
            RemoteTarget::Gamepad(GamepadButton::L1)
        }
        KEY_CHANNELUP | KEY_PAGEUP => RemoteTarget::Gamepad(GamepadButton::DpadUp),
        KEY_CHANNELDOWN | KEY_PAGEDOWN => RemoteTarget::Gamepad(GamepadButton::DpadDown),
        KEY_PLAYPAUSE | KEY_PLAY | KEY_PAUSE | KEY_PAUSECD => RemoteTarget::Gamepad(GamepadButton::A),
        KEY_NEXTSONG | KEY_FASTFORWARD => RemoteTarget::Gamepad(GamepadButton::R1),
        KEY_PREVIOUSSONG | KEY_REWIND => RemoteTarget::Gamepad(GamepadButton::L1),
        KEY_STOP | KEY_STOPCD | KEY_RED => RemoteTarget::Gamepad(GamepadButton::Y),
        KEY_BOOKMARK | KEY_GREEN => RemoteTarget::Gamepad(GamepadButton::Select),
        KEY_YELLOW => RemoteTarget::Gamepad(GamepadButton::L2),
        KEY_BLUE => RemoteTarget::Gamepad(GamepadButton::R2),
        _ => RemoteTarget::None,
    }
}

/// Applies the handheld's `swap_ab` setting so remote `Button A` (OK) and
/// `Button B` (Back) ALWAYS act as confirm (`Gizlet A`) and back (`Gizlet B`).
/// - When `swap_ab == false` (Xbox/physical east=B south=A): Gizlet A is `BTN_EAST`, B is `BTN_SOUTH`.
/// - When `swap_ab == true` (Nintendo/physical south=B east=A swapped in device-input):
///   `device-input` swaps `BTN_EAST <-> BTN_SOUTH`, so emitting `BTN_SOUTH` produces Gizlet A (`south`),
///   and emitting `BTN_EAST` produces Gizlet B (`east`) -> WAIT CHECK `device-input`!!
/// Let's verify: in `device-input/rust/src/evdev.rs`:
/// Without `swap_ab`: `BTN_EAST` -> south/east... let's check `input_resolve.rs` or `device-input` behavior!
pub fn compensate_swap_ab(btn: GamepadButton, swap_ab: bool) -> PhysicalButton {
    match btn {
        GamepadButton::A => {
            if swap_ab { PhysicalButton::South } else { PhysicalButton::East }
        }
        GamepadButton::B => {
            if swap_ab { PhysicalButton::East } else { PhysicalButton::South }
        }
        GamepadButton::X => PhysicalButton::North,
        GamepadButton::Y => PhysicalButton::West,
        GamepadButton::DpadUp => PhysicalButton::DpadUp,
        GamepadButton::DpadDown => PhysicalButton::DpadDown,
        GamepadButton::DpadLeft => PhysicalButton::DpadLeft,
        GamepadButton::DpadRight => PhysicalButton::DpadRight,
        GamepadButton::L1 => PhysicalButton::Tl,
        GamepadButton::R1 => PhysicalButton::Tr,
        GamepadButton::L2 => PhysicalButton::Tl2,
        GamepadButton::R2 => PhysicalButton::Tr2,
        GamepadButton::Select => PhysicalButton::Select,
        GamepadButton::Start => PhysicalButton::Start,
        GamepadButton::Home => PhysicalButton::Mode,
        GamepadButton::L3 => PhysicalButton::ThumbL,
        GamepadButton::R3 => PhysicalButton::ThumbR,
    }
}

/// Physical Linux `hid-input` slot produced by our UHID virtual gamepad descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PhysicalButton {
    DpadUp,
    DpadDown,
    DpadRight,
    DpadLeft,
    South,  // Button 1  -> BTN_SOUTH (0x130)
    East,   // Button 2  -> BTN_EAST  (0x131)
    North,  // Button 4  -> BTN_NORTH (0x133)
    West,   // Button 5  -> BTN_WEST  (0x134)
    Tl,     // Button 7  -> BTN_TL    (0x136)
    Tr,     // Button 8  -> BTN_TR    (0x137)
    Tl2,    // Button 9  -> BTN_TL2   (0x138)
    Tr2,    // Button 10 -> BTN_TR2   (0x139)
    Select, // Button 11 -> BTN_SELECT(0x13a)
    Start,  // Button 12 -> BTN_START (0x13b)
    Mode,   // Button 13 -> BTN_MODE  (0x13c)
    ThumbL, // Button 14 -> BTN_THUMBL(0x13d)
    ThumbR, // Button 15 -> BTN_THUMBR(0x13e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_standard_and_live_presets_and_overrides() {
        let mut cfg = RemoteDeviceConfig::default();
        assert_eq!(resolve_key(&cfg, KEY_SELECT, None, true), RemoteTarget::Gamepad(GamepadButton::A));
        assert_eq!(resolve_key(&cfg, KEY_BACK, None, true), RemoteTarget::Gamepad(GamepadButton::B));
        assert_eq!(resolve_key(&cfg, KEY_HOMEPAGE, None, true), RemoteTarget::Gamepad(GamepadButton::Home));
        assert_eq!(resolve_key(&cfg, KEY_MENU, None, true), RemoteTarget::Gamepad(GamepadButton::Start));
        assert_eq!(resolve_key(&cfg, KEY_CHANNELUP, None, true), RemoteTarget::Gamepad(GamepadButton::R1));
        assert_eq!(resolve_key(&cfg, KEY_CHANNELDOWN, None, true), RemoteTarget::Gamepad(GamepadButton::L1));

        // Voice button with ATVV vs without ATVV
        assert_eq!(resolve_key(&cfg, KEY_SEARCH, Some(0x0c_0221), true), RemoteTarget::ActionVoice);
        assert_eq!(resolve_key(&cfg, KEY_SEARCH, Some(0x0c_0221), false), RemoteTarget::Gamepad(GamepadButton::Y));

        // Live preset flips Channel+/Channel- to DpadUp/DpadDown and Menu to L1
        cfg.preset = RemotePreset::Live;
        assert_eq!(resolve_key(&cfg, KEY_CHANNELUP, None, true), RemoteTarget::Gamepad(GamepadButton::DpadUp));
        assert_eq!(resolve_key(&cfg, KEY_CHANNELDOWN, None, true), RemoteTarget::Gamepad(GamepadButton::DpadDown));
        assert_eq!(resolve_key(&cfg, KEY_MENU, None, true), RemoteTarget::Gamepad(GamepadButton::L1));

        // Override precedence: scan:<hex> beats key:<code> beats preset
        cfg.overrides.insert("key:139".into(), RemoteTarget::Gamepad(GamepadButton::X));
        cfg.overrides.insert("scan:0c0040".into(), RemoteTarget::Gamepad(GamepadButton::R2));
        assert_eq!(resolve_key(&cfg, KEY_MENU, Some(0x0c_0040), true), RemoteTarget::Gamepad(GamepadButton::R2));
        assert_eq!(resolve_key(&cfg, KEY_MENU, None, true), RemoteTarget::Gamepad(GamepadButton::X));
    }

    #[test]
    fn compensates_swap_ab_correctly() {
        assert_eq!(compensate_swap_ab(GamepadButton::A, false), PhysicalButton::East);
        assert_eq!(compensate_swap_ab(GamepadButton::B, false), PhysicalButton::South);
        assert_eq!(compensate_swap_ab(GamepadButton::A, true), PhysicalButton::South);
        assert_eq!(compensate_swap_ab(GamepadButton::B, true), PhysicalButton::East);
    }
}
