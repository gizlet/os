//! USB Audio and onboard sound card discovery from Linux ALSA procfs (`/proc/asound`).
//!
//! Discovers attached `snd-usb-audio` playback devices (for display names and
//! `vid:pid` lookup) and locates the onboard non-USB sound card without
//! assuming it always stays on ALSA card 0.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::usb::sanitize_descriptor_string;

/// An attached USB Audio playback sound card discovered from `/proc/asound`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbAudioCard {
    /// Numeric ALSA card index (e.g. `1` for `/proc/asound/card1`).
    pub card: u32,
    /// ALSA short card ID from `/proc/asound/cardN/id`.
    pub id: String,
    /// Lowercase `vid:pid` from `/proc/asound/cardN/usbid` (e.g. `3302:29e3`).
    pub usbid: String,
    /// Human-readable sanitized device name (e.g. `Moondrop USB Audio`).
    pub name: String,
    /// Playback PCM device number (usually `0` for `pcm0p`).
    pub playback_device: u32,
    /// Optional capture PCM device number on the same card (e.g. inline mic).
    pub capture_device: Option<u32>,
}

/// Lists attached USB Audio playback cards from `/proc/asound`.
pub fn playback_cards() -> Vec<UsbAudioCard> {
    #[cfg(target_os = "linux")]
    {
        playback_cards_from(Path::new("/proc/asound"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

/// Returns the preferred attached USB Audio playback card, keeping an already
/// active USB card (`existing_card`, `existing_usbid`) when still attached.
pub fn active_playback_card_prefer(existing: Option<(u32, &str)>) -> Option<UsbAudioCard> {
    choose_playback_card(&playback_cards(), existing)
}

/// Returns the first attached USB Audio playback card, if any.
pub fn active_playback_card() -> Option<UsbAudioCard> {
    active_playback_card_prefer(None)
}

/// Chooses which USB playback card to report: preserves an already active card
/// if still present, otherwise picks the lowest-index card.
pub fn choose_playback_card(
    cards: &[UsbAudioCard],
    existing: Option<(u32, &str)>,
) -> Option<UsbAudioCard> {
    if let Some((card_idx, usbid)) = existing {
        if let Some(found) = cards
            .iter()
            .find(|c| c.card == card_idx && c.usbid.eq_ignore_ascii_case(usbid))
        {
            return Some(found.clone());
        }
    }
    cards.first().cloned()
}

/// Returns the numeric ALSA card index of the onboard (non-USB, non-Loopback)
/// playback sound card, defaulting to `0` when `/proc/asound` is unavailable or
/// contains no onboard card.
pub fn onboard_card() -> u32 {
    #[cfg(target_os = "linux")]
    {
        onboard_card_from(Path::new("/proc/asound")).unwrap_or(0)
    }
    #[cfg(not(target_os = "linux"))]
    {
        0
    }
}

/// Returns whether an ALSA card `id` or `/proc/asound/cards` display name
/// identifies an HDMI/DisplayPort audio output rather than the handheld's
/// built-in analog speaker/headphone codec.
fn is_hdmi_card(id: &str, info: Option<&CardNameInfo>) -> bool {
    let has_hdmi = |s: &str| s.to_ascii_lowercase().contains("hdmi");
    has_hdmi(id)
        || info.is_some_and(|n| {
            n.short_name.as_deref().is_some_and(has_hdmi)
                || n.long_name.as_deref().is_some_and(has_hdmi)
        })
}

/// Discovers the onboard (non-USB, non-Loopback) ALSA card index from a
/// `/proc/asound`-shaped directory. Prefers the internal analog codec over
/// secondary HDMI audio cards (such as H700's `allwinner,hdmi`), and prefers
/// cards exposing a playback PCM.
pub fn onboard_card_from(asound_dir: &Path) -> Option<u32> {
    let cards = card_dirs(asound_dir);
    let card_names = fs::read_to_string(asound_dir.join("cards"))
        .map(|raw| parse_cards_names(&raw))
        .unwrap_or_default();
    let mut hdmi_playback = None;
    let mut non_hdmi_fallback = None;
    let mut hdmi_fallback = None;
    for (index, dir) in cards {
        if is_usb_card_dir(&dir) {
            continue;
        }
        let id = read_trim(&dir.join("id")).unwrap_or_default();
        if id.eq_ignore_ascii_case("Loopback") {
            continue;
        }
        let hdmi = is_hdmi_card(&id, card_names.get(&index));
        let has_playback = !pcm_devices(&dir, 'p').is_empty();
        if has_playback && !hdmi {
            return Some(index);
        }
        if has_playback && hdmi_playback.is_none() {
            hdmi_playback = Some(index);
        } else if !hdmi && non_hdmi_fallback.is_none() {
            non_hdmi_fallback = Some(index);
        } else if hdmi && hdmi_fallback.is_none() {
            hdmi_fallback = Some(index);
        }
    }
    hdmi_playback.or(non_hdmi_fallback).or(hdmi_fallback)
}

/// Discovers USB Audio playback cards from a `/proc/asound`-shaped directory.
/// Capture-only USB cards (such as microphones or webcams without playback PCMs)
/// are ignored.
pub fn playback_cards_from(asound_dir: &Path) -> Vec<UsbAudioCard> {
    let card_names = fs::read_to_string(asound_dir.join("cards"))
        .map(|raw| parse_cards_names(&raw))
        .unwrap_or_default();

    let mut out = Vec::new();
    for (card, dir) in card_dirs(asound_dir) {
        let Some(usbid) = read_usbid(&dir) else {
            continue;
        };
        let play_devs = pcm_devices(&dir, 'p');
        if play_devs.is_empty() {
            continue;
        }
        let capture_device = pcm_devices(&dir, 'c').into_iter().next();
        let id = read_trim(&dir.join("id")).unwrap_or_else(|| format!("card{card}"));
        let chosen_dev = play_devs[0];
        let stream_header_name = play_devs.iter().find_map(|&dev| {
            let raw = fs::read_to_string(dir.join(format!("stream{dev}"))).ok()?;
            parse_stream_header_name(&raw)
        });

        let name = choose_display_name(
            card_names.get(&card),
            stream_header_name.as_deref(),
            &id,
            &usbid,
        );

        out.push(UsbAudioCard {
            card,
            id,
            usbid,
            name,
            playback_device: chosen_dev,
            capture_device,
        });
    }
    out
}

#[derive(Default)]
struct CardNameInfo {
    short_name: Option<String>,
    long_name: Option<String>,
}

fn parse_cards_names(raw: &str) -> BTreeMap<u32, CardNameInfo> {
    let mut map = BTreeMap::new();
    let mut current: Option<u32> = None;
    for line in raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Some((idx, short_name)) = parse_cards_header_line(line) {
            current = Some(idx);
            map.insert(
                idx,
                CardNameInfo {
                    short_name,
                    long_name: None,
                },
            );
        } else if let Some(idx) = current {
            if let Some(info) = map.get_mut(&idx) {
                if info.long_name.is_none() {
                    info.long_name = strip_usb_location(line.trim());
                }
            }
        }
    }
    map
}

fn parse_cards_header_line(line: &str) -> Option<(u32, Option<String>)> {
    let trimmed = line.trim();
    let open = trimmed.find('[')?;
    let close = trimmed[open + 1..].find(']')?;
    let idx = trimmed[..open].trim().parse::<u32>().ok()?;
    let rest = trimmed[open + 1 + close + 1..]
        .trim()
        .trim_start_matches(':')
        .trim();
    let short = rest
        .split_once(" - ")
        .map(|(_, name)| name.trim())
        .unwrap_or(rest);
    Some((idx, sanitize_descriptor_string(short)))
}

fn parse_stream_header_name(raw: &str) -> Option<String> {
    let first = raw.lines().next()?.trim();
    let before_colon = first.split(" : ").next().unwrap_or(first);
    strip_usb_location(before_colon)
}

fn strip_usb_location(raw: &str) -> Option<String> {
    let before_at = raw.split(" at usb-").next().unwrap_or(raw);
    sanitize_descriptor_string(before_at)
}

fn choose_display_name(
    cards_info: Option<&CardNameInfo>,
    stream_name: Option<&str>,
    id: &str,
    usbid: &str,
) -> String {
    if let Some(long) = cards_info.and_then(|c| c.long_name.as_deref()) {
        return long.to_string();
    }
    if let Some(stream) = stream_name.filter(|s| !s.is_empty()) {
        return stream.to_string();
    }
    if let Some(short) = cards_info.and_then(|c| c.short_name.as_deref()) {
        return short.to_string();
    }
    if let Some(clean_id) = sanitize_descriptor_string(id) {
        return clean_id;
    }
    format!("USB Audio ({usbid})")
}

fn card_dirs(asound_dir: &Path) -> Vec<(u32, std::path::PathBuf)> {
    let Ok(entries) = fs::read_dir(asound_dir) else {
        return Vec::new();
    };
    let mut cards: Vec<(u32, std::path::PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let idx = name.strip_prefix("card")?.parse::<u32>().ok()?;
            e.file_type().ok().filter(|t| t.is_dir())?;
            Some((idx, e.path()))
        })
        .collect();
    cards.sort_by_key(|(idx, _)| *idx);
    cards
}

fn pcm_devices(card_dir: &Path, dir_char: char) -> Vec<u32> {
    let Ok(entries) = fs::read_dir(card_dir) else {
        return Vec::new();
    };
    let mut devs: Vec<u32> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let rest = name.strip_prefix("pcm")?;
            let dev_str = rest.strip_suffix(dir_char)?;
            let dev = dev_str.parse::<u32>().ok()?;
            Some(dev)
        })
        .collect();
    devs.sort_unstable();
    devs.dedup();
    devs
}

fn is_usb_card_dir(card_dir: &Path) -> bool {
    read_usbid(card_dir).is_some()
}

fn read_usbid(card_dir: &Path) -> Option<String> {
    let raw = read_trim(&card_dir.join("usbid"))?;
    let lower = raw.to_ascii_lowercase();
    (!lower.is_empty()).then_some(lower)
}

fn read_trim(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_asound(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gizlet-usb-audio-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn discovers_usb_playback_cards_skips_mic_only_and_finds_onboard_card() {
        let root = temp_asound("discover");

        // Card 0: USB headset (e.g. plugged in before boot, took card 0)
        let usb = root.join("card0");
        fs::create_dir_all(usb.join("pcm0p/sub0")).unwrap();
        fs::create_dir_all(usb.join("pcm0c/sub0")).unwrap();
        fs::write(usb.join("id"), "Audio\n").unwrap();
        fs::write(usb.join("usbid"), "3302:29E3\n").unwrap();
        fs::write(
            usb.join("stream0"),
            "Moondrop USB Audio at usb-ff300000.usb-1, full speed : USB Audio\n",
        )
        .unwrap();

        // Card 1: Onboard RK817 sound card (shifted to card 1 at boot)
        let onboard = root.join("card1");
        fs::create_dir_all(onboard.join("pcm0p/sub0")).unwrap();
        fs::write(onboard.join("id"), "R36S\n").unwrap();

        // Card 2: USB microphone (capture-only, no pcm*p) -> must be ignored!
        let mic = root.join("card2");
        fs::create_dir_all(mic.join("pcm0c/sub0")).unwrap();
        fs::write(mic.join("id"), "Mic\n").unwrap();
        fs::write(mic.join("usbid"), "0d8c:013c\n").unwrap();

        fs::write(
            root.join("cards"),
            "\
 0 [Audio          ]: USB-Audio - USB Audio
                      Moondrop USB Audio at usb-ff300000.usb-1, full speed
 1 [R36S           ]: simple-card - R36S
                      R36S
 2 [Mic            ]: USB-Audio - USB PnP Sound Device
                      C-Media USB Mic at usb-ff300000.usb-1.2, full speed
",
        )
        .unwrap();

        let usb_cards = playback_cards_from(&root);
        assert_eq!(usb_cards.len(), 1);
        assert_eq!(usb_cards[0].card, 0);
        assert_eq!(usb_cards[0].id, "Audio");
        assert_eq!(usb_cards[0].usbid, "3302:29e3");
        assert_eq!(usb_cards[0].name, "Moondrop USB Audio");
        assert_eq!(usb_cards[0].playback_device, 0);
        assert_eq!(usb_cards[0].capture_device, Some(0));

        assert_eq!(onboard_card_from(&root), Some(1));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn choose_playback_card_preserves_existing() {
        let a = UsbAudioCard {
            card: 1,
            id: "Audio".into(),
            usbid: "3302:29e3".into(),
            name: "USB Audio".into(),
            playback_device: 0,
            capture_device: None,
        };
        let b = UsbAudioCard {
            card: 2,
            id: "DAC".into(),
            usbid: "05ac:110a".into(),
            name: "USB-C to 3.5mm Headphone Jack Adapter".into(),
            playback_device: 0,
            capture_device: Some(0),
        };
        let list = [a.clone(), b.clone()];
        assert_eq!(choose_playback_card(&list, None), Some(a.clone()));
        assert_eq!(
            choose_playback_card(&list, Some((2, "05ac:110a"))),
            Some(b)
        );
        assert_eq!(
            choose_playback_card(&list, Some((3, "dead:beef"))),
            Some(a)
        );
    }

    #[test]
    fn onboard_card_prefers_internal_codec_over_hdmi_in_both_orders() {
        let base = std::env::temp_dir().join(format!("gizlet-onboard-hdmi-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        // Case 1: HDMI probes first as card0, internal H616 codec probes second as card1.
        let hdmi_first = base.join("hdmi-first");
        fs::create_dir_all(hdmi_first.join("card0/pcm0p")).unwrap();
        fs::create_dir_all(hdmi_first.join("card1/pcm0p")).unwrap();
        fs::write(hdmi_first.join("card0/id"), "allwinnerhdmi\n").unwrap();
        fs::write(hdmi_first.join("card1/id"), "H616AudioCodec\n").unwrap();
        fs::write(
            hdmi_first.join("cards"),
            " 0 [allwinnerhdmi  ]: allwinner_hdmi - allwinner,hdmi\n                      allwinner,hdmi\n 1 [H616AudioCodec ]: sun4i-codec - H616 Audio Codec\n                      h616-audio-codec\n",
        )
        .unwrap();
        assert_eq!(onboard_card_from(&hdmi_first), Some(1));

        // Case 2: internal codec probes first as card0, HDMI probes second as card1.
        let codec_first = base.join("codec-first");
        fs::create_dir_all(codec_first.join("card0/pcm0p")).unwrap();
        fs::create_dir_all(codec_first.join("card1/pcm0p")).unwrap();
        fs::write(codec_first.join("card0/id"), "H616AudioCodec\n").unwrap();
        fs::write(codec_first.join("card1/id"), "allwinnerhdmi\n").unwrap();
        fs::write(
            codec_first.join("cards"),
            " 0 [H616AudioCodec ]: sun4i-codec - H616 Audio Codec\n                      h616-audio-codec\n 1 [allwinnerhdmi  ]: allwinner_hdmi - allwinner,hdmi\n                      allwinner,hdmi\n",
        )
        .unwrap();
        assert_eq!(onboard_card_from(&codec_first), Some(0));

        let _ = fs::remove_dir_all(&base);
    }
}
