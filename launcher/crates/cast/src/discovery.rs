//! Discovers castable AirPlay screen-mirroring and audio receivers
//! (`_airplay._tcp.local` and `_raop._tcp.local`) over every physical LAN
//! interface, merging dual advertisements for the same device into a single
//! [`CastDevice`] and filtering out receivers that cannot be cast to from
//! Gizlet OS (native macOS AirPlay Receivers, ACL/account-restricted Apple
//! devices, password-locked endpoints, headless PIN-gated speakers, and
//! FairPlay/MFi-only classic RAOP targets).

use crate::{
    RAOP_CODEC_ALAC, RAOP_CODEC_PCM, RAOP_ENC_FAIRPLAY, RAOP_ENC_FAIRPLAY_V25, RAOP_ENC_MFI,
    RAOP_ENC_NONE, RAOP_ENC_RSA,
};
use gizlet_base::mdns::{self, ServiceInstance};
use gizlet_device::cast_status::{CastDevice, CastProtocol};
use std::time::Duration;

const AIRPLAY_SERVICE: &str = "_airplay._tcp.local";
const RAOP_SERVICE: &str = "_raop._tcp.local";
/// AirPlay `features` bit 7: Screen mirroring support.
const FEATURE_SCREEN: u64 = 1 << 7;
/// AirPlay `features` bit 9: Audio playback support.
const FEATURE_AUDIO: u64 = 1 << 9;
/// AirPlay `features` bit 48: CoreUtils / HAP pairing & encryption (AirPlay 2).
const FEATURE_HAP_PAIRING: u64 = 1 << 48;
/// AirPlay `flags` bit 3 (0x8): PIN required; bit 9 (0x200): One-time pairing PIN.
/// (Bit 11 / 0x800 is `DeviceSupportsRelay`, not a PIN requirement.)
const FLAG_PIN_REQUIRED: u64 = 0x08 | 0x200;
/// AirPlay `flags` bit 7 (0x80): receiver requires a password.
const FLAG_PASSWORD_REQUIRED: u64 = 0x80;

/// Returns whether an AirPlay `model` / RAOP `am` identifier belongs to a native
/// macOS computer (`Mac14,5`, `Mac16,5`, `MacBookPro18,1`, `MacBookAir10,1`,
/// `Macmini9,1`, `iMac21,1`, `MacPro7,1`, `MacStudio1,1`, `VirtualMac2,1`, etc.).
///
/// Native macOS AirPlay Receivers enforce Apple-ecosystem authentication /
/// confirmation and cannot be cast to from Gizlet OS. Third-party receivers
/// running on a Mac (e.g., UxPlay, AirServer, Shairport Sync) advertise non-Mac
/// model strings (`AppleTV3,2`, `ShairportSync`, etc.) and remain discoverable.
pub fn is_macos_model(model: &str) -> bool {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("macbook")
        || lower.starts_with("macmini")
        || lower.starts_with("macpro")
        || lower.starts_with("macstudio")
        || lower.starts_with("imac")
        || lower.starts_with("virtualmac")
    {
        return true;
    }
    // Apple Silicon Macs (M2+) use `Mac<digits>,<digits>` (e.g., `Mac14,5`, `Mac16,5`, `Mac17,3`).
    lower
        .strip_prefix("mac")
        .is_some_and(|rest| rest.as_bytes().first().is_some_and(u8::is_ascii_digit))
}

/// Returns whether a parsed [`CastDevice`] is eligible to appear in the UI's
/// Screen Cast / AirPlay Audio lists.
pub fn is_castable_device(device: &CastDevice) -> bool {
    if device.acl_restricted || is_macos_model(&device.model) {
        return false;
    }
    if device.protocol == CastProtocol::AirPlay1 && device.requires_pin {
        return false;
    }
    if !device.supports_screen && device.protocol == CastProtocol::AirPlay2 && device.requires_pin {
        return false;
    }
    true
}

struct MergedDevice {
    device: CastDevice,
    from_airplay: bool,
    password_required: bool,
}

impl MergedDevice {
    fn is_castable(&self) -> bool {
        if self.password_required || !is_castable_device(&self.device) {
            return false;
        }
        // Pure `_raop._tcp` AirPlay 1 receivers that advertise only FairPlay / MFi
        // encryption (neither unencrypted `et=0` nor RSA `et=1`) cannot be used
        // by our classic RAOP sender.
        if !self.from_airplay
            && self.device.protocol == CastProtocol::AirPlay1
            && self.device.raop_encryption != 0
            && (self.device.raop_encryption & (RAOP_ENC_NONE | RAOP_ENC_RSA)) == 0
        {
            return false;
        }
        true
    }
}

/// Browses both `_airplay._tcp.local` and `_raop._tcp.local` and returns all
/// discovered AirPlay devices (screen-capable, audio-only, or both).
pub fn scan_all(wait: Duration) -> Result<Vec<CastDevice>, String> {
    let raw = mdns::browse_services(&[AIRPLAY_SERVICE, RAOP_SERVICE], wait)?;
    Ok(parse_all_instances(raw))
}

/// Browses `_airplay._tcp.local` and returns screen-mirroring-capable receivers.
pub fn scan(wait: Duration) -> Result<Vec<CastDevice>, String> {
    let raw = mdns::browse_services(&[AIRPLAY_SERVICE], wait)?;
    Ok(parse_airplay_instances(raw))
}

/// Browses `_airplay._tcp.local` and `_raop._tcp.local` and returns audio-capable receivers.
pub fn scan_audio(wait: Duration) -> Result<Vec<CastDevice>, String> {
    Ok(scan_all(wait)?.into_iter().filter(|d| d.supports_audio).collect())
}

/// Parses raw mDNS `_airplay._tcp.local` instances into deduplicated,
/// screen-capable [`CastDevice`] entries.
pub fn parse_airplay_instances(instances: Vec<ServiceInstance>) -> Vec<CastDevice> {
    parse_all_instances(instances)
        .into_iter()
        .filter(|d| d.supports_screen)
        .collect()
}

/// Parses raw mDNS `_airplay._tcp.local` and `_raop._tcp.local` instances into
/// deduplicated, castable [`CastDevice`] entries with both screen and audio
/// capabilities. Uncastable receivers (macOS AirPlay Receivers, ACL/account-
/// restricted devices, password-locked receivers, headless PIN-gated AirPlay 2
/// speakers, and FairPlay/MFi-only RAOP speakers) are filtered out after
/// merging dual `_airplay._tcp` + `_raop._tcp` advertisements so an unrestricted
/// `_raop._tcp` record can never resurrect a filtered `_airplay._tcp` device.
pub fn parse_all_instances(instances: Vec<ServiceInstance>) -> Vec<CastDevice> {
    let mut airplay_insts = Vec::new();
    let mut raop_insts = Vec::new();
    for inst in instances {
        if inst.service == AIRPLAY_SERVICE {
            airplay_insts.push(inst);
        } else if inst.service == RAOP_SERVICE {
            raop_insts.push(inst);
        }
    }

    let mut merged: Vec<MergedDevice> = Vec::new();

    // Pass 1: Process `_airplay._tcp.local` first so its clean display name,
    // `deviceid`, `acl`/`act`, and primary port take precedence when merging `_raop._tcp`.
    for inst in airplay_insts {
        let Some(ip) = inst.address else {
            continue;
        };
        if inst.port == 0 {
            continue;
        }
        let features = parse_features(inst.txt.get("features").map(String::as_str).unwrap_or(""));
        let supports_screen = features == 0 || (features & FEATURE_SCREEN) != 0;
        let supports_audio = features == 0 || (features & FEATURE_AUDIO) != 0;
        if !supports_screen && !supports_audio {
            continue;
        }
        let device_id = inst
            .txt
            .get("deviceid")
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{ip}:{}", inst.port));
        let model = inst.txt.get("model").cloned().unwrap_or_default();
        let srcvers = inst.txt.get("srcvers").cloned().unwrap_or_default();
        let flags = parse_hex_u64(inst.txt.get("flags").map(String::as_str).unwrap_or(""));
        let pw = parse_bool_flag(inst.txt.get("pw").map(String::as_str));
        let password_required = pw || (flags & FLAG_PASSWORD_REQUIRED) != 0;
        // `acl >= 1`: HomeKit "Only People Sharing This Home" (1) or Admin (2).
        // `act >= 2`: macOS "Current User" (same Apple Account only, even when `acl=0`).
        // (`act=1` with `acl=0` is HomeKit-managed "Anyone on the Same Network", which is open.)
        let acl = inst.txt.get("acl").map(|v| parse_hex_u64(v)).unwrap_or(0);
        let act = inst.txt.get("act").map(|v| parse_hex_u64(v)).unwrap_or(0);
        let acl_restricted = acl >= 1 || act >= 2;
        let major_ver = srcvers.split('.').next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        let protocol = if (features & FEATURE_HAP_PAIRING) != 0 || major_ver >= 366 {
            CastProtocol::AirPlay2
        } else {
            CastProtocol::AirPlay1
        };
        // Screen-capable AirPlay 2 receivers (Apple TV, AirPlay 2 TVs) may prompt
        // an on-screen 4-digit PIN; headless audio speakers do not have a screen
        // unless PIN flags are explicitly advertised.
        let requires_pin = password_required
            || (flags & FLAG_PIN_REQUIRED) != 0
            || (supports_screen && protocol == CastProtocol::AirPlay2);
        let name = clean_name(&inst.name, &ip.to_string());

        let ip_str = ip.to_string();
        if let Some(existing) = merged.iter_mut().find(|m| same_device(&m.device, &device_id, &ip_str, inst.port)) {
            existing.device.supports_screen |= supports_screen;
            existing.device.supports_audio |= supports_audio;
            existing.device.acl_restricted |= acl_restricted;
            existing.password_required |= password_required;
            existing.device.requires_pin |= requires_pin;
            if existing.device.model.is_empty() && !model.is_empty() {
                existing.device.model = model;
            }
        } else {
            merged.push(MergedDevice {
                device: CastDevice {
                    id: device_id,
                    name,
                    address: ip_str,
                    port: inst.port,
                    raop_port: None,
                    model,
                    protocol,
                    requires_pin,
                    supports_screen,
                    supports_audio,
                    raop_codecs: 0,
                    raop_encryption: 0,
                    acl_restricted,
                },
                from_airplay: true,
                password_required,
            });
        }
    }

    // Pass 2: Merge `_raop._tcp.local` into existing AirPlay devices or add
    // RAOP-only speakers (e.g., AirPort Express, Shairport Sync, older AVRs).
    for inst in raop_insts {
        let Some(ip) = inst.address else {
            continue;
        };
        if inst.port == 0 {
            continue;
        }
        let ip_str = ip.to_string();
        let (mac_id, display_name) = split_raop_instance_name(&inst.name);
        let device_id = mac_id.unwrap_or_else(|| format!("{ip_str}:{}", inst.port));
        let codecs = parse_raop_codecs(inst.txt.get("cn").map(String::as_str).unwrap_or(""));
        let encryption = parse_raop_encryption(inst.txt.get("et").map(String::as_str).unwrap_or(""));
        let features = parse_features(inst.txt.get("ft").map(String::as_str).unwrap_or(""));
        let flags = parse_hex_u64(inst.txt.get("sf").map(String::as_str).unwrap_or(""));
        let pw = parse_bool_flag(inst.txt.get("pw").map(String::as_str));
        let password_required = pw || (flags & FLAG_PASSWORD_REQUIRED) != 0;
        let acl = inst.txt.get("acl").map(|v| parse_hex_u64(v)).unwrap_or(0);
        let act = inst.txt.get("act").map(|v| parse_hex_u64(v)).unwrap_or(0);
        let acl_restricted = acl >= 1 || act >= 2;
        let vs = inst.txt.get("vs").cloned().unwrap_or_default();
        let model = inst.txt.get("am").cloned().unwrap_or_default();

        if let Some(existing) = merged.iter_mut().find(|m| same_device(&m.device, &device_id, &ip_str, inst.port)) {
            existing.device.supports_audio = true;
            existing.device.raop_port = Some(inst.port);
            if codecs != 0 {
                existing.device.raop_codecs |= codecs;
            }
            if encryption != 0 {
                existing.device.raop_encryption |= encryption;
            }
            if existing.device.model.is_empty() && !model.is_empty() {
                existing.device.model = model;
            }
            if password_required {
                existing.password_required = true;
                existing.device.requires_pin = true;
            }
            if (flags & FLAG_PIN_REQUIRED) != 0 {
                existing.device.requires_pin = true;
            }
            if acl_restricted {
                existing.device.acl_restricted = true;
            }
            continue;
        }

        let major_ver = vs.split('.').next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        let protocol = if (features & FEATURE_HAP_PAIRING) != 0 || major_ver >= 366 {
            CastProtocol::AirPlay2
        } else {
            CastProtocol::AirPlay1
        };
        let requires_pin = password_required || (flags & FLAG_PIN_REQUIRED) != 0;
        let name = clean_name(display_name, &ip_str);
        merged.push(MergedDevice {
            device: CastDevice {
                id: device_id,
                name,
                address: ip_str,
                port: inst.port,
                raop_port: Some(inst.port),
                model,
                protocol,
                requires_pin,
                supports_screen: false,
                supports_audio: true,
                raop_codecs: codecs,
                raop_encryption: encryption,
                acl_restricted,
            },
            from_airplay: false,
            password_required,
        });
    }

    let mut devices: Vec<CastDevice> = merged
        .into_iter()
        .filter(MergedDevice::is_castable)
        .map(|m| m.device)
        .collect();
    devices.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    devices
}

fn same_device(d: &CastDevice, device_id: &str, ip: &str, port: u16) -> bool {
    if d.id.eq_ignore_ascii_case(device_id) {
        return true;
    }
    if let (Some(a), Some(b)) = (normalize_mac(&d.id), normalize_mac(device_id)) {
        if a == b {
            return true;
        }
    }
    d.address == ip && (d.port == port || d.raop_port == Some(port))
}

fn normalize_mac(raw: &str) -> Option<String> {
    let hex: String = raw.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() == 12 {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

/// Splits a RAOP instance name (`4072185BF780@JBL BAR 1300_BFA0`) into a
/// colon-formatted MAC device ID (`40:72:18:5B:F7:80`) and display name.
fn split_raop_instance_name(raw: &str) -> (Option<String>, &str) {
    if let Some((prefix, rest)) = raw.split_once('@') {
        let hex: String = prefix.chars().filter(|c| c.is_ascii_hexdigit()).collect();
        if hex.len() == 12 {
            let formatted = format!(
                "{}:{}:{}:{}:{}:{}",
                &hex[0..2],
                &hex[2..4],
                &hex[4..6],
                &hex[6..8],
                &hex[8..10],
                &hex[10..12]
            )
            .to_ascii_uppercase();
            return (Some(formatted), rest);
        }
        return (None, rest);
    }
    (None, raw)
}

fn parse_raop_codecs(raw: &str) -> u8 {
    let mut mask = 0u8;
    for tok in raw.split(',') {
        match tok.trim() {
            "0" => mask |= RAOP_CODEC_PCM,
            "1" => mask |= RAOP_CODEC_ALAC,
            _ => {}
        }
    }
    mask
}

fn parse_raop_encryption(raw: &str) -> u8 {
    let mut mask = 0u8;
    for tok in raw.split(',') {
        match tok.trim() {
            "0" => mask |= RAOP_ENC_NONE,
            "1" => mask |= RAOP_ENC_RSA,
            "3" => mask |= RAOP_ENC_FAIRPLAY,
            "4" => mask |= RAOP_ENC_MFI,
            "5" => mask |= RAOP_ENC_FAIRPLAY_V25,
            _ => {}
        }
    }
    mask
}

fn parse_bool_flag(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| {
        let t = v.trim();
        t == "1" || t.eq_ignore_ascii_case("true")
    })
}

/// Parses AirPlay TXT `features` (`0xLOW,0xHIGH` or `0xLOW`) into a 64-bit mask.
pub fn parse_features(raw: &str) -> u64 {
    let mut parts = raw.split(',');
    let low = parse_hex_u64(parts.next().unwrap_or(""));
    let high = parse_hex_u64(parts.next().unwrap_or(""));
    (high << 32) | (low & 0xffff_ffff)
}

fn parse_hex_u64(raw: &str) -> u64 {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).unwrap_or(0)
    } else {
        trimmed.parse::<u64>().unwrap_or(0)
    }
}

fn clean_name(raw: &str, fallback: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Builds a synthetic `_airplay._tcp.local` `ServiceInstance` for unit tests.
#[cfg(test)]
pub(crate) fn test_instance(name: &str, ip: [u8; 4], port: u16, txt: &[(&str, &str)]) -> ServiceInstance {
    test_service_instance(AIRPLAY_SERVICE, name, ip, port, txt)
}

/// Builds a synthetic `ServiceInstance` for any service type for unit tests.
#[cfg(test)]
pub(crate) fn test_service_instance(
    service: &str,
    name: &str,
    ip: [u8; 4],
    port: u16,
    txt: &[(&str, &str)],
) -> ServiceInstance {
    let mut map = std::collections::BTreeMap::new();
    for &(k, v) in txt {
        map.insert(k.to_lowercase(), v.to_string());
    }
    ServiceInstance {
        service: service.into(),
        name: name.into(),
        host: format!("{name}.local"),
        address: Some(std::net::Ipv4Addr::from(ip)),
        port,
        txt: map,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_macos_and_audio_only_and_classifies_airplay1_vs_airplay2() {
        let instances = vec![
            // Xiaomi Mi Projector (AirPlay 1 Raw, supports screen, no PIN)
            test_instance(
                "MiProjA1-45791",
                [192, 168, 4, 204],
                52266,
                &[
                    ("deviceid", "2E:38:80:06:13:BA"),
                    ("features", "0x5A7FFFF7,0x1E"),
                    ("model", "AppleTV3,1"),
                    ("srcvers", "220.68"),
                    ("pw", "0"),
                ],
            ),
            // Native macOS AirPlay Receiver ("Anyone on the Same Network", acl=0) -> filtered out!
            test_instance(
                "idy's MacBook Pro",
                [192, 168, 4, 21],
                7000,
                &[
                    ("acl", "0"),
                    ("deviceid", "16:2B:44:99:AA:2C"),
                    ("features", "0x4A7FCFD5,0x38174FDE"),
                    ("model", "Mac14,5"),
                    ("srcvers", "960.13.25"),
                    ("flags", "0x4"),
                ],
            ),
            // Native macOS AirPlay Receiver ("Current User", act=2, flags=0x204) -> filtered out!
            test_instance(
                "idy's MacBook Pro (2)",
                [192, 168, 4, 22],
                7000,
                &[
                    ("act", "2"),
                    ("acl", "0"),
                    ("deviceid", "1E:EB:3C:B3:F9:B7"),
                    ("features", "0x4A7FCFD5,0x38174FDE"),
                    ("model", "Mac16,5"),
                    ("srcvers", "1005.13.5"),
                    ("flags", "0x204"),
                ],
            ),
            // Open AirPlay 2 Apple TV (acl=0, on-screen 4-digit PIN) -> kept!
            test_instance(
                "Living Room Apple TV",
                [192, 168, 4, 30],
                7000,
                &[
                    ("acl", "0"),
                    ("deviceid", "AA:BB:CC:DD:EE:10"),
                    ("features", "0x4A7FCFD5,0x38174FDE"),
                    ("model", "AppleTV14,1"),
                    ("srcvers", "750.2"),
                    ("flags", "0x204"),
                ],
            ),
            // Restricted Apple TV (acl=1 "Only People Sharing This Home") -> filtered out!
            test_instance(
                "Bedroom Apple TV",
                [192, 168, 4, 31],
                7000,
                &[
                    ("act", "1"),
                    ("acl", "1"),
                    ("deviceid", "AA:BB:CC:DD:EE:11"),
                    ("features", "0x4A7FCFD5,0x38174FDE"),
                    ("model", "AppleTV14,1"),
                    ("srcvers", "750.2"),
                    ("flags", "0x404"),
                ],
            ),
            // Audio-only open HomePod (bit 7 unset -> filtered out of screen-only list)
            test_instance(
                "Living Room HomePod",
                [192, 168, 4, 50],
                7000,
                &[
                    ("act", "1"),
                    ("acl", "0"),
                    ("deviceid", "AA:11:22:33:44:55"),
                    ("features", "0x445F8A00,0x1C340"),
                    ("model", "AudioAccessory5,1"),
                    ("srcvers", "750.2"),
                ],
            ),
        ];

        let devices = parse_airplay_instances(instances);
        assert_eq!(devices.len(), 2, "only MiProjA1 and open Apple TV should remain: {devices:?}");
        assert!(!devices.iter().any(|d| d.name.contains("MacBook")), "native macOS receivers must be hidden");
        assert!(!devices.iter().any(|d| d.name == "Bedroom Apple TV"), "acl=1 Apple TV must be hidden");

        let atv = devices.iter().find(|d| d.name == "Living Room Apple TV").unwrap();
        assert_eq!(atv.protocol, CastProtocol::AirPlay2);
        assert!(atv.requires_pin);
        assert!(atv.supports_screen && atv.supports_audio);

        let proj = devices.iter().find(|d| d.name == "MiProjA1-45791").unwrap();
        assert_eq!(proj.protocol, CastProtocol::AirPlay1);
        assert!(!proj.requires_pin);
        assert_eq!(proj.port, 52266);
    }

    #[test]
    fn merges_airplay_and_raop_records_and_drops_uncastable_receivers() {
        let instances = vec![
            // Real HomePod Mini (audio-only AirPlay 2 with acl=1 -> filtered out even with _raop._tcp!)
            test_instance(
                "G HomePod Mini White",
                [192, 168, 1, 80],
                7000,
                &[
                    ("act", "1"),
                    ("acl", "1"),
                    ("deviceid", "D6:E3:38:31:30:3F"),
                    ("features", "0x4A7FCA00,0x3C356BD0"),
                    ("flags", "0x80404"),
                    ("model", "AudioAccessory5,1"),
                    ("srcvers", "1005.13.2"),
                ],
            ),
            test_service_instance(
                RAOP_SERVICE,
                "D6E33831303F@G HomePod Mini White",
                [192, 168, 1, 80],
                7000,
                &[
                    ("cn", "0,1,2,3"),
                    ("et", "0,3,5"),
                    ("ft", "0x4A7FCA00,0x3C356BD0"),
                    ("am", "AudioAccessory5,1"),
                    ("vs", "1005.13.2"),
                ],
            ),
            // Open HomePod (act=1, acl=0 "Anyone on the Same Network", flags=0xa0c04 with bit 11 Relay) -> kept!
            test_instance(
                "Open HomePod",
                [192, 168, 1, 82],
                7000,
                &[
                    ("act", "1"),
                    ("acl", "0"),
                    ("deviceid", "DA:F1:4D:58:AB:61"),
                    ("features", "0x4A7FCA00,0x3C354BD0"),
                    ("flags", "0xa0c04"),
                    ("model", "AudioAccessory1,1"),
                    ("srcvers", "1005.13.2"),
                ],
            ),
            test_service_instance(
                RAOP_SERVICE,
                "DAF14D58AB61@Open HomePod",
                [192, 168, 1, 82],
                7000,
                &[
                    ("cn", "0,1,2,3"),
                    ("et", "0,3,5"),
                    ("ft", "0x4A7FCA00,0x3C354BD0"),
                    ("am", "AudioAccessory1,1"),
                    ("vs", "1005.13.2"),
                ],
            ),
            // Mac advertising only _raop._tcp (am=Mac14,5) -> still filtered out!
            test_service_instance(
                RAOP_SERVICE,
                "162B4499AA2C@idy's MacBook Pro",
                [192, 168, 1, 83],
                7000,
                &[
                    ("cn", "0,1,2,3"),
                    ("et", "0,3,5"),
                    ("ft", "0x4A7FCFD5,0x38174FDE"),
                    ("am", "Mac14,5"),
                    ("sf", "0x4"),
                    ("vs", "960.13.25"),
                ],
            ),
            // Password-locked speaker (pw=true) -> filtered out!
            test_instance(
                "Locked Speaker",
                [192, 168, 1, 84],
                7000,
                &[
                    ("acl", "0"),
                    ("pw", "true"),
                    ("deviceid", "12:34:56:78:9A:BC"),
                    ("features", "0xC05F8A00,0x1C340"),
                    ("flags", "0x84"),
                    ("model", "SonosOne"),
                    ("srcvers", "366.0"),
                ],
            ),
            // Pure RAOP speaker requiring FairPlay/MFi only (no et=0 or et=1) -> filtered out!
            test_service_instance(
                RAOP_SERVICE,
                "DEADBEEFCAFE@MFi Only Speaker",
                [192, 168, 1, 85],
                5000,
                &[("cn", "1"), ("et", "3,5"), ("am", "VendorSpeaker")],
            ),
            // Real JBL BAR 1300 (audio-only AirPlay 2 with acl=0, no PIN) -> kept!
            test_instance(
                "JBL BAR 1300_BFA0",
                [192, 168, 1, 81],
                7000,
                &[
                    ("acl", "0"),
                    ("deviceid", "40:72:18:5B:F7:80"),
                    ("features", "0xC05F8A00,0x1C340"),
                    ("flags", "0x4"),
                    ("model", "JBL BAR 1300"),
                    ("srcvers", "366.0"),
                ],
            ),
            test_service_instance(
                RAOP_SERVICE,
                "4072185BF780@JBL BAR 1300_BFA0",
                [192, 168, 1, 81],
                7000,
                &[("cn", "0,1"), ("et", "0"), ("ft", "0xC05F8A00,0x1C340"), ("vs", "366.0")],
            ),
            // Real Xiaomi TV S85 (AirPlay 1 Raw screen + RAOP audio) -> kept!
            test_instance(
                "客厅的小米电视 S85",
                [192, 168, 1, 69],
                47000,
                &[
                    ("deviceid", "4c:24:ce:2b:b3:c4"),
                    ("features", "0x527FFFF7,0x1E"),
                    ("flags", "0x4"),
                    ("pw", "0"),
                    ("model", "AppleTV3,2"),
                    ("srcvers", "220.68"),
                ],
            ),
            test_service_instance(
                RAOP_SERVICE,
                "4c24ce2bb3c4@客厅的小米电视 S85",
                [192, 168, 1, 69],
                47000,
                &[("cn", "1,2,3"), ("et", "0,3,5"), ("vs", "220.68")],
            ),
            // Pure classic AirPlay 1 RAOP speaker (e.g., AirPort Express / Shairport Sync) -> kept!
            test_service_instance(
                RAOP_SERVICE,
                "AABBCCDDEEFF@Desk Speaker",
                [192, 168, 1, 90],
                5000,
                &[("cn", "0,1"), ("et", "0,1"), ("am", "ShairportSync"), ("pw", "false")],
            ),
        ];

        let all = parse_all_instances(instances);
        assert_eq!(all.len(), 4, "expected Open HomePod, JBL, Xiaomi TV, Desk Speaker; got: {all:?}");
        assert!(!all.iter().any(|d| d.name == "G HomePod Mini White"), "acl=1 HomePod must not be resurrected by _raop._tcp");
        assert!(!all.iter().any(|d| d.name.contains("MacBook")), "Mac _raop._tcp must be filtered out");
        assert!(!all.iter().any(|d| d.name == "Locked Speaker"), "password-protected receiver must be filtered out");
        assert!(!all.iter().any(|d| d.name == "MFi Only Speaker"), "FairPlay/MFi-only classic RAOP must be filtered out");

        let hp = all.iter().find(|d| d.name == "Open HomePod").unwrap();
        assert!(!hp.supports_screen && hp.supports_audio);
        assert_eq!(hp.protocol, CastProtocol::AirPlay2);
        assert!(!hp.requires_pin, "bit 11 (0x800 Relay) must not flag HomePod as requiring a PIN");
        assert!(!hp.acl_restricted, "act=1 with acl=0 is open Anyone on the Same Network");
        assert_eq!(hp.raop_codecs, RAOP_CODEC_PCM | RAOP_CODEC_ALAC);
        assert_eq!(hp.raop_port, Some(7000));

        let jbl = all.iter().find(|d| d.name == "JBL BAR 1300_BFA0").unwrap();
        assert!(!jbl.supports_screen && jbl.supports_audio);
        assert_eq!(jbl.protocol, CastProtocol::AirPlay2);
        assert!(!jbl.requires_pin);
        assert!(!jbl.acl_restricted);
        assert_eq!(jbl.raop_encryption, RAOP_ENC_NONE);

        let tv = all.iter().find(|d| d.name == "客厅的小米电视 S85").unwrap();
        assert!(tv.supports_screen && tv.supports_audio);
        assert_eq!(tv.protocol, CastProtocol::AirPlay1);
        assert_eq!(tv.raop_codecs, RAOP_CODEC_ALAC);
        assert_eq!(tv.raop_encryption, RAOP_ENC_NONE | RAOP_ENC_FAIRPLAY | RAOP_ENC_FAIRPLAY_V25);

        let desk = all.iter().find(|d| d.name == "Desk Speaker").unwrap();
        assert!(!desk.supports_screen && desk.supports_audio);
        assert_eq!(desk.id, "AA:BB:CC:DD:EE:FF");
        assert_eq!(desk.protocol, CastProtocol::AirPlay1);
        assert_eq!(desk.port, 5000);
        assert_eq!(desk.audio_port(), 5000);
        assert_eq!(desk.raop_encryption, RAOP_ENC_NONE | RAOP_ENC_RSA);
    }

    #[test]
    fn recognizes_native_macos_models_without_matching_tvs_or_speakers() {
        for mac in [
            "Mac14,5",
            "Mac16,5",
            "Mac17,3",
            "MacBookPro18,1",
            "MacBookAir10,1",
            "MacBook10,1",
            "Macmini9,1",
            "MacPro7,1",
            "MacStudio1,1",
            "iMac21,1",
            "iMacPro1,1",
            "VirtualMac2,1",
        ] {
            assert!(is_macos_model(mac), "{mac} should be detected as macOS");
        }
        for other in [
            "",
            "AppleTV3,2",
            "AppleTV14,1",
            "AudioAccessory5,1",
            "JBL BAR 1300",
            "TERNCY-GW02",
            "ShairportSync",
            "MacAudio Speaker",
        ] {
            assert!(!is_macos_model(other), "{other} must not be classified as macOS");
        }
    }

    #[test]
    fn parses_split_64bit_features_mask() {
        assert_eq!(parse_features("0x5A7FFFF7,0x1E"), (0x1Eu64 << 32) | 0x5A7FFFF7);
        assert_ne!(parse_features("0x5A7FFFF7,0x1E") & FEATURE_SCREEN, 0);
        assert_ne!(parse_features("0x5A7FFFF7,0x1E") & FEATURE_AUDIO, 0);
        assert_eq!(parse_features("0x445F8A00,0x1C340") & FEATURE_SCREEN, 0);
        assert_ne!(parse_features("0x445F8A00,0x1C340") & FEATURE_AUDIO, 0);
    }
}
