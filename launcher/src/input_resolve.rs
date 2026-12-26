//! `gizlet input resolve`: outputs the effective Gizlet input mapping resolved
//! by [`gizlet_device_input::InputConfig::load`] (reading `GIZLET_INPUT_CONFIG`
//! and applying `GIZLET_SWAP_AB` per `gizlet/device-input` v1 rules).
//!
//! Engine-port launch scripts (`retroarch`, `ppsspp`, `supertux`, etc.) run on
//! the host before `pivot_root`/`chroot` and can consume `--sh` with POSIX
//! `sh` + `awk` (no `jq` or `python`), or consume the default JSON output.

use gizlet_device_input::{Button, InputConfig, BUTTONS, KEYS, POSITIONS, TARGETS};
use serde::ser::{SerializeMap, Serializer};
use serde::Serialize;
use std::fmt::Write as _;

pub const USAGE: &str = "usage: gizlet input resolve [--json | --sh]";

/// Runs `gizlet input ...` and returns its exit status.
pub fn run(args: &[String]) -> i32 {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["resolve"] | ["resolve", "--json"] => {
            let config = InputConfig::load();
            println!("{}", format_json(&config));
            0
        }
        ["resolve", "--sh"] => {
            let config = InputConfig::load();
            print!("{}", format_sh(&config));
            0
        }
        _ => {
            eprintln!("{USAGE}");
            2
        }
    }
}

/// Whether the resolved gamepad mapping swaps the Nintendo-style A (east) and
/// B (south) face buttons: `a` maps to `south` (and not `east`) while `b` maps
/// to `east` (and not `south`).
///
/// Computed purely from the resolved [`InputConfig`] returned by
/// `gizlet-device-input`, so `GIZLET_INPUT_CONFIG` overrides and
/// `GIZLET_SWAP_AB` precedence are handled in one place.
pub fn swap_ab_resolved(config: &InputConfig) -> bool {
    let east = gizlet_device_input::position_index("east").expect("east in POSITIONS");
    let south = gizlet_device_input::position_index("south").expect("south in POSITIONS");
    let a = &config.gamepad[Button::A as usize];
    let b = &config.gamepad[Button::B as usize];
    a.contains(&south) && !a.contains(&east) && b.contains(&east) && !b.contains(&south)
}

/// Resolves the effective A/B swap boolean given an [`InputConfig`] and the
/// saved `swap_ab` setting.
///
/// A mapping loaded from `GIZLET_INPUT_CONFIG` (`from_file == true`) decides A
/// and B itself (`device-input` ignores `swap_ab`), so the file's resolved
/// bindings take precedence even when they disagree with `setting_swap_ab`.
pub fn effective_swap_ab(config: &InputConfig, setting_swap_ab: bool) -> bool {
    if config.from_file {
        swap_ab_resolved(config)
    } else {
        setting_swap_ab
    }
}

fn normalize_deadzone(value: f32) -> f32 {
    if !value.is_finite() || value <= 0.0 {
        0.0
    } else {
        value.clamp(0.0, 0.9)
    }
}

struct KeyboardMap<'a>(&'a [Vec<usize>; 24]);

impl Serialize for KeyboardMap<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(TARGETS.len()))?;
        for (index, target) in TARGETS.iter().enumerate() {
            let keys: Vec<&'static str> = self.0[index].iter().map(|&k| KEYS[k]).collect();
            map.serialize_entry(target, &keys)?;
        }
        map.end()
    }
}

struct GamepadMap<'a>(&'a [Vec<usize>; BUTTONS]);

impl Serialize for GamepadMap<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(BUTTONS))?;
        for button in Button::ALL {
            let positions: Vec<&'static str> = self.0[button as usize].iter().map(|&p| POSITIONS[p]).collect();
            map.serialize_entry(button.name(), &positions)?;
        }
        map.end()
    }
}

#[derive(Serialize)]
struct StickDeadzone {
    deadzone: f32,
}

#[derive(Serialize)]
struct Sticks {
    left: StickDeadzone,
    right: StickDeadzone,
}

#[derive(Serialize)]
struct ResolvedJson<'a> {
    version: u8,
    from_file: bool,
    swap_ab: bool,
    keyboard: KeyboardMap<'a>,
    gamepad: GamepadMap<'a>,
    sticks: Sticks,
}

/// Formats `config` as pretty JSON matching the `gizlet/device-input` v1 schema
/// plus `from_file` and resolved `swap_ab` fields.
pub fn format_json(config: &InputConfig) -> String {
    let payload = ResolvedJson {
        version: 1,
        from_file: config.from_file,
        swap_ab: swap_ab_resolved(config),
        keyboard: KeyboardMap(&config.keyboard),
        gamepad: GamepadMap(&config.gamepad),
        sticks: Sticks {
            left: StickDeadzone { deadzone: normalize_deadzone(config.deadzone[0]) },
            right: StickDeadzone { deadzone: normalize_deadzone(config.deadzone[1]) },
        },
    };
    serde_json::to_string_pretty(&payload).expect("serialize resolved input config")
}

/// Formats `config` as newline-delimited POSIX shell assignments (`KEY=VALUE`)
/// safe for `eval`, `awk -F=`, and `while IFS='=' read -r k v`.
///
/// Multiple bindings for a target are comma-separated; unbound targets have an
/// empty value. Every value comes from `gizlet-device-input`'s static ASCII
/// identifier tables or finite deadzones, so no quoting or escaping is needed.
pub fn format_sh(config: &InputConfig) -> String {
    let mut out = String::with_capacity(1024);
    let _ = writeln!(out, "GIZLET_INPUT_VERSION=1");
    let _ = writeln!(out, "GIZLET_INPUT_FROM_FILE={}", u8::from(config.from_file));
    let _ = writeln!(out, "GIZLET_SWAP_AB_RESOLVED={}", u8::from(swap_ab_resolved(config)));
    for button in Button::ALL {
        let upper = button.name().to_ascii_uppercase();
        let positions: Vec<&str> = config.gamepad[button as usize].iter().map(|&p| POSITIONS[p]).collect();
        let _ = writeln!(out, "GIZLET_GAMEPAD_{upper}={}", positions.join(","));
    }
    for (index, target) in TARGETS.iter().enumerate() {
        let upper = target.to_ascii_uppercase();
        let keys: Vec<&str> = config.keyboard[index].iter().map(|&k| KEYS[k]).collect();
        let _ = writeln!(out, "GIZLET_KEYBOARD_{upper}={}", keys.join(","));
    }
    let _ = writeln!(out, "GIZLET_DEADZONE_LEFT={}", normalize_deadzone(config.deadzone[0]));
    let _ = writeln!(out, "GIZLET_DEADZONE_RIGHT={}", normalize_deadzone(config.deadzone[1]));
    out
}

const SDL_R36S_HEADER: &str = "19000000010000008811000088010000,r36s_Gamepad,";
const SDL_R36S_TAIL: &str = "guide:b10,leftx:a0,lefty:a1,rightx:a2,righty:a3,platform:Linux,";
const SDL_VPAD_TAIL: &str = "guide:b8,leftx:a0,lefty:a1,rightx:a3,righty:a4,platform:Linux,";

/// SDL2 2.24+ reflected CRC-16/IBM (polynomial `0xA001`, init `0`) matching
/// `SDL_crc16()` in `src/stdlib/SDL_crc16.c`.
pub fn sdl_crc16(bytes: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in bytes {
        crc ^= u16::from(b);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xA001;
            } else {
                crc >>= 1;
            }
        }
    }
    crc
}

/// Formats an SDL2 Linux evdev joystick GUID (`bustype`, `crc16`, `vendor`, `product`, `version`).
pub fn format_sdl_guid(bustype: u16, crc16: u16, vendor: u16, product: u16, version: u16) -> String {
    let words: [u16; 8] = [bustype, crc16, vendor, 0, product, 0, version, 0];
    let mut out = String::with_capacity(32);
    for w in words {
        let [lo, hi] = w.to_le_bytes();
        let _ = write!(out, "{lo:02x}{hi:02x}");
    }
    out
}

const SDL_BUTTONS: [(&str, Button); BUTTONS] = [
    ("a", Button::A),
    ("b", Button::B),
    ("x", Button::X),
    ("y", Button::Y),
    ("leftshoulder", Button::L1),
    ("rightshoulder", Button::R1),
    ("lefttrigger", Button::L2),
    ("righttrigger", Button::R2),
    ("back", Button::Select),
    ("start", Button::Start),
    ("leftstick", Button::L3),
    ("rightstick", Button::R3),
    ("dpup", Button::Up),
    ("dpdown", Button::Down),
    ("dpleft", Button::Left),
    ("dpright", Button::Right),
];

fn sdl_vpad_code(position: &str) -> Option<&'static str> {
    match position {
        "south" => Some("b0"),
        "east" => Some("b1"),
        "north" => Some("b2"),
        "west" => Some("b3"),
        "left_shoulder" => Some("b4"),
        "right_shoulder" => Some("b5"),
        "left_trigger" => Some("a2"),
        "right_trigger" => Some("a5"),
        "back" => Some("b6"),
        "start" => Some("b7"),
        "guide" => Some("b8"),
        "left_stick" => Some("b9"),
        "right_stick" => Some("b10"),
        "dpad_up" => Some("h0.1"),
        "dpad_down" => Some("h0.4"),
        "dpad_left" => Some("h0.8"),
        "dpad_right" => Some("h0.2"),
        _ => None,
    }
}

fn sdl_button_code(position: &str) -> Option<&'static str> {
    match position {
        "south" => Some("b0"),
        "east" => Some("b1"),
        "north" => Some("b2"),
        "west" => Some("b3"),
        "left_shoulder" => Some("b4"),
        "right_shoulder" => Some("b5"),
        "left_trigger" => Some("b6"),
        "right_trigger" => Some("b7"),
        "back" => Some("b8"),
        "start" => Some("b9"),
        "guide" => Some("b10"),
        "left_stick" => Some("b11"),
        "right_stick" => Some("b12"),
        "dpad_up" => Some("b13"),
        "dpad_down" => Some("b14"),
        "dpad_left" => Some("b15"),
        "dpad_right" => Some("b16"),
        _ => None,
    }
}

/// Formats `config` as newline-separated SDL2/SDL3 `SDL_GAMECONTROLLERCONFIG`
/// mapping entries covering:
/// 1. `gizlet-inputd`'s canonical Xbox 360 virtual gamepad (`045e:028e` v0x0110)
///    with SDL2 2.24+/SDL3 CRC16 GUID (`030081b85e0400008e02000010010000`),
/// 2. the same virtual gamepad with zero-CRC GUID (`030000005e0400008e02000010010000`)
///    for older SDL2 binaries, and
/// 3. legacy `19000000010000008811000088010000,r36s_Gamepad` fallback when
///    `gizlet-inputd` is not active.
pub fn format_sdl_gamecontrollerconfig(config: &InputConfig) -> String {
    let mut vpad_body = String::with_capacity(200);
    let mut r36s_body = String::with_capacity(200);
    for (sdl, button) in SDL_BUTTONS {
        for &pos_idx in &config.gamepad[button as usize] {
            if let Some(code) = sdl_vpad_code(POSITIONS[pos_idx]) {
                let _ = write!(vpad_body, "{sdl}:{code},");
                break;
            }
        }
        for &pos_idx in &config.gamepad[button as usize] {
            if let Some(code) = sdl_button_code(POSITIONS[pos_idx]) {
                let _ = write!(r36s_body, "{sdl}:{code},");
                break;
            }
        }
    }
    let crc = sdl_crc16(crate::inputd::VPAD_NAME.as_bytes());
    let guid_crc = format_sdl_guid(
        crate::inputd::VPAD_BUS,
        crc,
        crate::inputd::VPAD_VENDOR,
        crate::inputd::VPAD_PRODUCT,
        crate::inputd::VPAD_VERSION,
    );
    let guid_zero = format_sdl_guid(
        crate::inputd::VPAD_BUS,
        0,
        crate::inputd::VPAD_VENDOR,
        crate::inputd::VPAD_PRODUCT,
        crate::inputd::VPAD_VERSION,
    );
    let name = crate::inputd::VPAD_NAME;
    format!(
        "{guid_crc},{name},{vpad_body}{SDL_VPAD_TAIL}\n\
         {guid_zero},{name},{vpad_body}{SDL_VPAD_TAIL}\n\
         {SDL_R36S_HEADER}{r36s_body}{SDL_R36S_TAIL}"
    )
}

/// Loads `GIZLET_INPUT_CONFIG` (without reading `GIZLET_SWAP_AB`), applies
/// `swap_ab`, and returns the formatted `SDL_GAMECONTROLLERCONFIG` string.
pub fn sdl_gamecontrollerconfig(swap_ab: bool) -> String {
    let mut config = InputConfig::load_mapping();
    config.swap_ab(swap_ab);
    format_sdl_gamecontrollerconfig(&config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn default_json_matches_v1_schema_and_roundtrips() {
        let config = InputConfig::default();
        let text = format_json(&config);
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["version"], 1);
        assert_eq!(parsed["from_file"], false);
        assert_eq!(parsed["swap_ab"], false);
        assert_eq!(parsed["gamepad"]["a"], serde_json::json!(["east"]));
        assert_eq!(parsed["gamepad"]["b"], serde_json::json!(["south"]));
        assert_eq!(parsed["gamepad"]["select"], serde_json::json!(["back"]));
        assert_eq!(parsed["keyboard"]["a"], serde_json::json!(["Space", "Enter", "KeyK"]));
        assert_eq!(parsed["keyboard"]["select"], serde_json::json!(["KeyO"]));
        assert_eq!(parsed["keyboard"]["start"], serde_json::json!(["KeyP"]));
        assert_eq!(parsed["sticks"]["left"]["deadzone"], serde_json::json!(0.2));
        assert_eq!(parsed["sticks"]["right"]["deadzone"], serde_json::json!(0.18));

        let roundtrip = InputConfig::parse(&text).expect("output is a valid v1 input config");
        assert_eq!(roundtrip, InputConfig { from_file: true, ..config });
    }

    #[test]
    fn default_sh_output_is_posix_safe_and_complete() {
        let config = InputConfig::default();
        let text = format_sh(&config);
        assert!(text.ends_with('\n'));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3 + BUTTONS + TARGETS.len() + 2);
        assert!(lines.contains(&"GIZLET_INPUT_VERSION=1"));
        assert!(lines.contains(&"GIZLET_INPUT_FROM_FILE=0"));
        assert!(lines.contains(&"GIZLET_SWAP_AB_RESOLVED=0"));
        assert!(lines.contains(&"GIZLET_GAMEPAD_A=east"));
        assert!(lines.contains(&"GIZLET_GAMEPAD_B=south"));
        assert!(lines.contains(&"GIZLET_GAMEPAD_X=north"));
        assert!(lines.contains(&"GIZLET_GAMEPAD_Y=west"));
        assert!(lines.contains(&"GIZLET_GAMEPAD_L1=left_shoulder"));
        assert!(lines.contains(&"GIZLET_GAMEPAD_R1=right_shoulder"));
        assert!(lines.contains(&"GIZLET_GAMEPAD_L2=left_trigger"));
        assert!(lines.contains(&"GIZLET_GAMEPAD_R2=right_trigger"));
        assert!(lines.contains(&"GIZLET_GAMEPAD_SELECT=back"));
        assert!(lines.contains(&"GIZLET_GAMEPAD_START=start"));
        assert!(lines.contains(&"GIZLET_GAMEPAD_L3=left_stick"));
        assert!(lines.contains(&"GIZLET_GAMEPAD_R3=right_stick"));
        assert!(lines.contains(&"GIZLET_GAMEPAD_UP=dpad_up"));
        assert!(lines.contains(&"GIZLET_KEYBOARD_A=Space,Enter,KeyK"));
        assert!(lines.contains(&"GIZLET_KEYBOARD_B=Backspace,KeyJ"));
        assert!(lines.contains(&"GIZLET_KEYBOARD_SELECT=KeyO"));
        assert!(lines.contains(&"GIZLET_KEYBOARD_START=KeyP"));
        assert!(lines.contains(&"GIZLET_KEYBOARD_L3="));
        assert!(lines.contains(&"GIZLET_KEYBOARD_RIGHT_STICK_UP=KeyR"));
        assert!(lines.contains(&"GIZLET_DEADZONE_LEFT=0.2"));
        assert!(lines.contains(&"GIZLET_DEADZONE_RIGHT=0.18"));

        for line in lines {
            let (key, value) = line.split_once('=').expect("KEY=VALUE format");
            assert!(!key.is_empty() && key.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'), "{key}");
            assert!(
                value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b',' | b'.')),
                "unsafe shell value in {line}"
            );
        }
    }

    #[test]
    fn swap_ab_swaps_gamepad_only_and_sets_resolved_flag() {
        let mut config = InputConfig::default();
        config.swap_ab(true);
        assert!(swap_ab_resolved(&config));

        let sh = format_sh(&config);
        let lines: Vec<&str> = sh.lines().collect();
        assert!(lines.contains(&"GIZLET_INPUT_FROM_FILE=0"));
        assert!(lines.contains(&"GIZLET_SWAP_AB_RESOLVED=1"));
        assert!(lines.contains(&"GIZLET_GAMEPAD_A=south"));
        assert!(lines.contains(&"GIZLET_GAMEPAD_B=east"));
        assert!(lines.contains(&"GIZLET_KEYBOARD_A=Space,Enter,KeyK"));
        assert!(lines.contains(&"GIZLET_KEYBOARD_B=Backspace,KeyJ"));

        let parsed: Value = serde_json::from_str(&format_json(&config)).unwrap();
        assert_eq!(parsed["from_file"], false);
        assert_eq!(parsed["swap_ab"], true);
        assert_eq!(parsed["gamepad"]["a"], serde_json::json!(["south"]));
        assert_eq!(parsed["gamepad"]["b"], serde_json::json!(["east"]));
    }

    #[test]
    fn custom_config_file_overrides_swap_ab_and_formats_multi_and_unbound() {
        let mut config = InputConfig::parse(
            r#"{
                "version": 1,
                "keyboard": { "a": ["Space", "Escape", "KeyZ"], "x": [] },
                "gamepad": { "a": ["east", "west"], "b": ["south"], "l3": [] },
                "sticks": { "left": { "deadzone": 0.35 }, "right": { "deadzone": 1.5 } }
            }"#,
        )
        .unwrap();
        // A file decides A and B itself, so swap_ab(true) leaves it untouched.
        config.swap_ab(true);
        assert!(!swap_ab_resolved(&config));

        let sh = format_sh(&config);
        let lines: Vec<&str> = sh.lines().collect();
        assert!(lines.contains(&"GIZLET_INPUT_FROM_FILE=1"));
        assert!(lines.contains(&"GIZLET_SWAP_AB_RESOLVED=0"));
        assert!(lines.contains(&"GIZLET_GAMEPAD_A=east,west"));
        assert!(lines.contains(&"GIZLET_GAMEPAD_B=south"));
        assert!(lines.contains(&"GIZLET_GAMEPAD_L3="));
        // Reserved Escape dropped.
        assert!(lines.contains(&"GIZLET_KEYBOARD_A=Space,KeyZ"));
        assert!(lines.contains(&"GIZLET_KEYBOARD_X="));
        assert!(lines.contains(&"GIZLET_DEADZONE_LEFT=0.35"));
        assert!(lines.contains(&"GIZLET_DEADZONE_RIGHT=0.9"));
    }

    #[test]
    fn custom_config_file_that_explicitly_swaps_ab_reports_swap_ab_resolved() {
        let config = InputConfig::parse(
            r#"{
                "version": 1,
                "gamepad": { "a": ["south"], "b": ["east"] }
            }"#,
        )
        .unwrap();
        assert!(swap_ab_resolved(&config));

        let parsed: Value = serde_json::from_str(&format_json(&config)).unwrap();
        assert_eq!(parsed["from_file"], true);
        assert_eq!(parsed["swap_ab"], true);
        assert!(format_sh(&config).lines().any(|l| l == "GIZLET_SWAP_AB_RESOLVED=1"));
    }

    #[test]
    fn ambiguous_or_unusual_ab_mapping_reports_swap_ab_false() {
        let both = InputConfig::parse(
            r#"{
                "version": 1,
                "gamepad": { "a": ["south", "east"], "b": ["east"] }
            }"#,
        )
        .unwrap();
        assert!(!swap_ab_resolved(&both));

        let custom = InputConfig::parse(
            r#"{
                "version": 1,
                "gamepad": { "a": ["north"], "b": ["west"] }
            }"#,
        )
        .unwrap();
        assert!(!swap_ab_resolved(&custom));
    }

    #[test]
    fn deadzone_normalization_handles_negative_zero_and_non_finite() {
        assert_eq!(normalize_deadzone(-0.0).to_string(), "0");
        assert_eq!(normalize_deadzone(-1.0).to_string(), "0");
        assert_eq!(normalize_deadzone(f32::NAN).to_string(), "0");
        assert_eq!(normalize_deadzone(f32::INFINITY).to_string(), "0");
        assert_eq!(normalize_deadzone(0.95).to_string(), "0.9");
        assert_eq!(normalize_deadzone(0.2).to_string(), "0.2");
        assert_eq!(normalize_deadzone(0.18).to_string(), "0.18");
    }

    #[test]
    fn effective_swap_ab_prefers_file_mapping_when_disagreeing_with_setting() {
        let default_cfg = InputConfig::default();
        assert!(!effective_swap_ab(&default_cfg, false));
        assert!(effective_swap_ab(&default_cfg, true));

        let file_swapped = InputConfig::parse(r#"{"version":1,"gamepad":{"a":["south"],"b":["east"]}}"#).unwrap();
        assert!(effective_swap_ab(&file_swapped, false));
        assert!(effective_swap_ab(&file_swapped, true));

        let file_unswapped = InputConfig::parse(r#"{"version":1,"gamepad":{"a":["east"],"b":["south"]}}"#).unwrap();
        assert!(!effective_swap_ab(&file_unswapped, false));
        assert!(!effective_swap_ab(&file_unswapped, true));
    }

    #[test]
    fn sdl_gamecontrollerconfig_formats_default_swapped_and_custom() {
        assert_eq!(sdl_crc16(b"Microsoft X-Box 360 pad"), 0xb881);
        let default_cfg = InputConfig::default();
        let formatted = format_sdl_gamecontrollerconfig(&default_cfg);
        let lines: Vec<&str> = formatted.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(
            lines[0],
            "030081b85e0400008e02000010010000,Microsoft X-Box 360 pad,a:b1,b:b0,x:b2,y:b3,leftshoulder:b4,rightshoulder:b5,lefttrigger:a2,righttrigger:a5,back:b6,start:b7,leftstick:b9,rightstick:b10,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,guide:b8,leftx:a0,lefty:a1,rightx:a3,righty:a4,platform:Linux,"
        );
        assert_eq!(
            lines[1],
            "030000005e0400008e02000010010000,Microsoft X-Box 360 pad,a:b1,b:b0,x:b2,y:b3,leftshoulder:b4,rightshoulder:b5,lefttrigger:a2,righttrigger:a5,back:b6,start:b7,leftstick:b9,rightstick:b10,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,guide:b8,leftx:a0,lefty:a1,rightx:a3,righty:a4,platform:Linux,"
        );
        assert_eq!(
            lines[2],
            "19000000010000008811000088010000,r36s_Gamepad,a:b1,b:b0,x:b2,y:b3,leftshoulder:b4,rightshoulder:b5,lefttrigger:b6,righttrigger:b7,back:b8,start:b9,leftstick:b11,rightstick:b12,dpup:b13,dpdown:b14,dpleft:b15,dpright:b16,guide:b10,leftx:a0,lefty:a1,rightx:a2,righty:a3,platform:Linux,"
        );

        let mut swapped = InputConfig::default();
        swapped.swap_ab(true);
        let swapped_str = format_sdl_gamecontrollerconfig(&swapped);
        assert_eq!(swapped_str.lines().filter(|l| l.contains(",a:b0,b:b1,")).count(), 3);

        // Multi-binding picks the first valid position; unbound buttons are omitted.
        let custom = InputConfig::parse(
            r#"{"version":1,"gamepad":{"a":["west","east"],"b":["north"],"l3":[]}}"#,
        )
        .unwrap();
        let custom_str = format_sdl_gamecontrollerconfig(&custom);
        for line in custom_str.lines() {
            assert!(line.contains(",a:b3,b:b2,"), "{line}");
            assert!(!line.contains("leftstick:"), "{line}");
            assert_eq!(line.matches(",a:").count(), 1, "{line}");
        }
    }
}
