//! Discovers AirPlay screen-mirroring receivers (`_airplay._tcp.local`) over
//! every physical LAN interface while filtering out audio-only speakers.

use crate::cast::{CastDevice, CastProtocol};
use crate::print::mdns::{self, ServiceInstance};
use std::time::Duration;

const AIRPLAY_SERVICE: &str = "_airplay._tcp.local";
/// AirPlay `features` bit 7: Screen mirroring support.
const FEATURE_SCREEN: u64 = 1 << 7;
/// AirPlay `features` bit 48: CoreUtils / HAP pairing & encryption (AirPlay 2).
const FEATURE_HAP_PAIRING: u64 = 1 << 48;
/// AirPlay `flags` bit 3 (0x8): PIN required; bit 11 (0x800): One-time pairing PIN.
const FLAG_PIN_REQUIRED: u64 = 0x08 | 0x800;

/// Browses `_airplay._tcp.local` and returns screen-mirroring-capable receivers.
pub fn scan(wait: Duration) -> Result<Vec<CastDevice>, String> {
    let raw = mdns::browse_services(&[AIRPLAY_SERVICE], wait)?;
    Ok(parse_airplay_instances(raw))
}

/// Parses raw mDNS `_airplay._tcp.local` instances into deduplicated,
/// screen-capable [`CastDevice`] entries.
pub fn parse_airplay_instances(instances: Vec<ServiceInstance>) -> Vec<CastDevice> {
    let mut devices: Vec<CastDevice> = Vec::new();
    for inst in instances {
        if inst.service != AIRPLAY_SERVICE {
            continue;
        }
        let Some(ip) = inst.address else {
            continue;
        };
        if inst.port == 0 {
            continue;
        }
        let features = parse_features(inst.txt.get("features").map(String::as_str).unwrap_or(""));
        // Filter out audio-only receivers (HomePods, speakers, soundbars).
        if features != 0 && (features & FEATURE_SCREEN) == 0 {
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
        let pw = inst
            .txt
            .get("pw")
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        let major_ver = srcvers.split('.').next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        let protocol = if (features & FEATURE_HAP_PAIRING) != 0 || major_ver >= 366 {
            CastProtocol::AirPlay2
        } else {
            CastProtocol::AirPlay1
        };
        let requires_pin = pw || (flags & FLAG_PIN_REQUIRED) != 0 || protocol == CastProtocol::AirPlay2;
        let name = clean_name(&inst.name, &ip.to_string());

        let key_matches = |d: &CastDevice| {
            d.id.eq_ignore_ascii_case(&device_id) || (d.address == ip.to_string() && d.port == inst.port)
        };
        if !devices.iter().any(key_matches) {
            devices.push(CastDevice {
                id: device_id,
                name,
                address: ip.to_string(),
                port: inst.port,
                model,
                protocol,
                requires_pin,
            });
        }
    }
    devices.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    devices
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

/// Builds a synthetic `ServiceInstance` for unit tests.
#[cfg(test)]
pub(crate) fn test_instance(name: &str, ip: [u8; 4], port: u16, txt: &[(&str, &str)]) -> ServiceInstance {
    let mut map = std::collections::BTreeMap::new();
    for &(k, v) in txt {
        map.insert(k.to_lowercase(), v.to_string());
    }
    ServiceInstance {
        service: AIRPLAY_SERVICE.into(),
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
    fn filters_audio_only_speakers_and_classifies_airplay1_vs_airplay2() {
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
            // macOS AirPlay Receiver (AirPlay 2 HAP, real Mac14,5 features mask)
            test_instance(
                "idy's MacBook Pro",
                [192, 168, 4, 21],
                7000,
                &[
                    ("deviceid", "16:2B:44:99:AA:2C"),
                    ("features", "0x4A7FCFD5,0x38174FDE"),
                    ("model", "Mac14,5"),
                    ("srcvers", "960.13.25"),
                    ("flags", "0x204"),
                ],
            ),
            // Audio-only HomePod (bit 7 unset -> must be filtered out)
            test_instance(
                "Living Room HomePod",
                [192, 168, 4, 50],
                7000,
                &[
                    ("deviceid", "AA:11:22:33:44:55"),
                    ("features", "0x445F8A00,0x1C340"),
                    ("model", "AudioAccessory5,1"),
                    ("srcvers", "750.2"),
                ],
            ),
        ];

        let devices = parse_airplay_instances(instances);
        assert_eq!(devices.len(), 2);
        let mac = devices.iter().find(|d| d.name.contains("MacBook")).unwrap();
        assert_eq!(mac.protocol, CastProtocol::AirPlay2);
        assert!(mac.requires_pin);

        let proj = devices.iter().find(|d| d.name == "MiProjA1-45791").unwrap();
        assert_eq!(proj.protocol, CastProtocol::AirPlay1);
        assert!(!proj.requires_pin);
        assert_eq!(proj.port, 52266);
    }

    #[test]
    fn parses_split_64bit_features_mask() {
        assert_eq!(parse_features("0x5A7FFFF7,0x1E"), (0x1Eu64 << 32) | 0x5A7FFFF7);
        assert_ne!(parse_features("0x5A7FFFF7,0x1E") & FEATURE_SCREEN, 0);
        assert_eq!(parse_features("0x445F8A00,0x1C340") & FEATURE_SCREEN, 0);
    }
}
