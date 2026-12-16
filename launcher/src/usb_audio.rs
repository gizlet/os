//! USB Audio sound card discovery and playback stream capability probing.
//!
//! Reads Linux ALSA procfs (`/proc/asound`) to discover attached `snd-usb-audio`
//! playback devices, probe their hardware-supported PCM formats, channel counts
//! and sample rates from `stream<D>`, and locate the onboard non-USB sound card
//! without assuming it always stays on ALSA card 0.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::usb::sanitize_descriptor_string;

/// ALSA `dmix` slave formats ranked from most universally compatible and
/// lowest USB Full-Speed bandwidth (`S16_LE`) to higher-bit-depth packed/padded
/// formats (`S32_LE`, `S24_LE`, `S24_3LE`, etc.).
const DMIX_FORMATS: &[&str] = &[
    "S16_LE",
    "S32_LE",
    "S24_LE",
    "S24_3LE",
    "S16_BE",
    "S32_BE",
    "U8",
];

/// Formats natively accepted by ALSA's built-in `softvol` plugin without an
/// intervening `plug` layer.
const SOFTVOL_FORMATS: &[&str] = &[
    "S16_LE",
    "S16_BE",
    "S32_LE",
    "S32_BE",
    "S24_3LE",
    "S24_3BE",
];

/// Sample rates preferred for USB Audio playback: 48 kHz first because USB
/// Full-Speed 1 ms isochronous frames divide 48 kHz cleanly into exact integer
/// packets (48 frames/ms), followed by 44.1 kHz and common UAC rates.
const PREFERRED_RATES: &[u32] = &[
    48_000, 44_100, 96_000, 32_000, 88_200, 24_000, 22_050, 16_000, 192_000, 176_400,
];

/// Hardware-supported ALSA playback format chosen for a USB Audio card's `dmix`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaybackFormat {
    pub format: String,
    pub channels: u32,
    pub rate: u32,
}

impl PlaybackFormat {
    /// Whether ALSA `softvol` can sit directly above a `dmix` using this format.
    pub fn supports_direct_softvol(&self) -> bool {
        SOFTVOL_FORMATS.contains(&self.format.as_str())
    }
}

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
    /// Best `dmix`-compatible hardware format parsed from `stream<D>`, or `None`
    /// when the device exposes no `dmix`-supported format (routes via `plughw`).
    pub dmix_format: Option<PlaybackFormat>,
}

impl UsbAudioCard {
    /// Deterministic ALSA `dmix` IPC key in `5000..=5999` (disjoint from cast
    /// `4096`, onboard `4097`, and Bluetooth bridge `4098`). Incorporating the
    /// card, device, format, channels, and rate prevents SHM parameter mismatch
    /// collisions when hot-swapping between USB DACs with different formats.
    pub fn dmix_ipc_key(&self, fmt: &PlaybackFormat) -> u32 {
        let mut h: u32 = 2166136261;
        let mix = |h: &mut u32, bytes: &[u8]| {
            for &b in bytes {
                *h ^= u32::from(b);
                *h = h.wrapping_mul(16777619);
            }
        };
        mix(&mut h, &self.card.to_le_bytes());
        mix(&mut h, &self.playback_device.to_le_bytes());
        mix(&mut h, &fmt.rate.to_le_bytes());
        mix(&mut h, &fmt.channels.to_le_bytes());
        mix(&mut h, fmt.format.as_bytes());
        5000 + (h % 1000)
    }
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
/// routed USB card (`existing_card`, `existing_usbid`) when still attached.
pub fn active_playback_card_prefer(
    existing: Option<(u32, &str)>,
) -> Option<UsbAudioCard> {
    choose_playback_card(&playback_cards(), existing)
}

/// Returns the first attached USB Audio playback card, if any.
pub fn active_playback_card() -> Option<UsbAudioCard> {
    active_playback_card_prefer(None)
}

/// Chooses which USB playback card should be routed: preserves an already
/// routed card if still present, otherwise picks the lowest-index card.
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

        // Pick the first playback PCM device with a parsed dmix-compatible format;
        // otherwise keep the lowest-numbered playback PCM for plughw fallback.
        let mut chosen_dev = play_devs[0];
        let mut chosen_fmt = None;
        let mut stream_header_name = None;
        for &dev in &play_devs {
            let stream_path = dir.join(format!("stream{dev}"));
            let Ok(raw) = fs::read_to_string(&stream_path) else {
                continue;
            };
            if stream_header_name.is_none() {
                stream_header_name = parse_stream_header_name(&raw);
            }
            if let Some(fmt) = parse_stream_playback_format(&raw) {
                chosen_dev = dev;
                chosen_fmt = Some(fmt);
                break;
            }
        }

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
            dmix_format: chosen_fmt,
        });
    }
    out
}

/// Parses a `snd-usb-audio` `/proc/asound/cardN/streamD` file and returns the
/// best `dmix`-compatible playback format, or `None` if no supported format is
/// advertised under `Playback:`.
pub fn parse_stream_playback_format(raw: &str) -> Option<PlaybackFormat> {
    #[derive(Default)]
    struct Altset {
        formats: Vec<String>,
        channels: Option<u32>,
        discrete_rates: Vec<u32>,
        continuous_rates: Option<(u32, u32)>,
    }

    let mut altsets: Vec<Altset> = Vec::new();
    let mut current: Option<Altset> = None;
    let mut in_playback = false;

    let flush = |cur: &mut Option<Altset>, out: &mut Vec<Altset>| {
        if let Some(a) = cur.take() {
            if !a.formats.is_empty() && a.channels.is_some() {
                out.push(a);
            }
        }
    };

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let unindented = !line.starts_with([' ', '\t']);
        if unindented {
            flush(&mut current, &mut altsets);
            in_playback = trimmed == "Playback:";
            continue;
        }
        if !in_playback {
            continue;
        }
        if trimmed.starts_with("Interface ") || trimmed.starts_with("Altset ") {
            flush(&mut current, &mut altsets);
            if trimmed.starts_with("Altset ") {
                current = Some(Altset::default());
            }
            continue;
        }
        let Some(alt) = current.as_mut() else {
            continue;
        };
        if let Some(rest) = trimmed.strip_prefix("Format:") {
            for tok in rest.split(|c: char| c.is_whitespace() || c == ',') {
                let tok = tok.trim();
                if !tok.is_empty() {
                    alt.formats.push(tok.to_string());
                }
            }
        } else if let Some(rest) = trimmed.strip_prefix("Channels:") {
            if let Some(ch) = rest.split_whitespace().next().and_then(|s| s.parse::<u32>().ok()) {
                if ch > 0 {
                    alt.channels = Some(ch);
                }
            }
        } else if let Some(rest) = trimmed.strip_prefix("Rates:") {
            parse_rates_spec(rest, &mut alt.discrete_rates, &mut alt.continuous_rates);
        }
    }
    flush(&mut current, &mut altsets);

    let mut best: Option<((u8, u32, usize, usize, u32), PlaybackFormat)> = None;
    for alt in altsets {
        let Some(channels) = alt.channels else {
            continue;
        };
        let Some(rate) = choose_rate(&alt.discrete_rates, alt.continuous_rates) else {
            continue;
        };
        let channel_tier = match channels {
            2 => 0,
            1 => 1,
            _ => 2,
        };
        let rate_rank = PREFERRED_RATES
            .iter()
            .position(|&r| r == rate)
            .unwrap_or(PREFERRED_RATES.len());

        for fmt in &alt.formats {
            let Some(fmt_rank) = DMIX_FORMATS.iter().position(|&f| f == fmt.as_str()) else {
                continue;
            };
            let key = (channel_tier, channels, fmt_rank, rate_rank, rate);
            let replace = best.as_ref().is_none_or(|(best_key, _)| key < *best_key);
            if replace {
                best = Some((
                    key,
                    PlaybackFormat {
                        format: fmt.clone(),
                        channels,
                        rate,
                    },
                ));
            }
        }
    }

    best.map(|(_, fmt)| fmt)
}

fn parse_rates_spec(
    raw: &str,
    discrete: &mut Vec<u32>,
    continuous: &mut Option<(u32, u32)>,
) {
    let clean = raw.split('(').next().unwrap_or(raw).trim();
    if let Some((lo_s, hi_s)) = clean.split_once('-') {
        if let (Ok(lo), Ok(hi)) = (lo_s.trim().parse::<u32>(), hi_s.trim().parse::<u32>()) {
            if lo > 0 && hi >= lo {
                *continuous = Some((lo, hi));
                return;
            }
        }
    }
    for part in clean.split(|c: char| c == ',' || c.is_whitespace()) {
        if let Ok(rate) = part.trim().parse::<u32>() {
            if rate > 0 {
                discrete.push(rate);
            }
        }
    }
}

fn choose_rate(discrete: &[u32], continuous: Option<(u32, u32)>) -> Option<u32> {
    for &pref in PREFERRED_RATES {
        if discrete.contains(&pref)
            || continuous.is_some_and(|(lo, hi)| pref >= lo && pref <= hi)
        {
            return Some(pref);
        }
    }
    if !discrete.is_empty() {
        return discrete
            .iter()
            .copied()
            .filter(|&r| r <= 48_000)
            .max()
            .or_else(|| discrete.iter().copied().min());
    }
    continuous.map(|(lo, hi)| 48_000u32.clamp(lo, hi))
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
            "\
Moondrop USB Audio at usb-ff300000.usb-1, full speed : USB Audio

Playback:
  Status: Stop
  Interface 1
    Altset 1
    Format: S16_LE
    Channels: 2
    Endpoint: 0x01 (1 OUT) (ADAPTIVE)
    Rates: 44100, 48000
    Bits: 16
  Interface 1
    Altset 2
    Format: S24_3LE
    Channels: 2
    Endpoint: 0x01 (1 OUT) (ADAPTIVE)
    Rates: 44100, 48000, 96000
    Bits: 24

Capture:
  Status: Stop
  Interface 2
    Altset 1
    Format: S16_LE
    Channels: 1
    Endpoint: 0x82 (2 IN) (SYNC)
    Rates: 48000
",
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

        // Card 4: ALSA Loopback -> must be ignored for both USB and onboard!
        let lo = root.join("card4");
        fs::create_dir_all(lo.join("pcm0p/sub0")).unwrap();
        fs::write(lo.join("id"), "Loopback\n").unwrap();

        fs::write(
            root.join("cards"),
            "\
 0 [Audio          ]: USB-Audio - USB Audio
                      Moondrop USB Audio at usb-ff300000.usb-1, full speed
 1 [R36S           ]: simple-card - R36S
                      R36S
 2 [Mic            ]: USB-Audio - USB PnP Sound Device
                      C-Media USB Mic at usb-ff300000.usb-1.2, full speed
 4 [Loopback       ]: Loopback - Loopback
                      Loopback 1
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
        assert_eq!(
            usb_cards[0].dmix_format,
            Some(PlaybackFormat {
                format: "S16_LE".into(),
                channels: 2,
                rate: 48_000,
            })
        );

        // Onboard discovery skips USB card 0 and Loopback card 4, finding RK817 on card 1.
        assert_eq!(onboard_card_from(&root), Some(1));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_s24_3le_only_continuous_rates_and_mono_streams() {
        let s24_only = "\
CX31993 USB-C DAC at usb-ff300000.usb-1, high speed : USB Audio

Playback:
  Status: Stop
  Interface 1
    Altset 1
    Format: S24_3LE
    Channels: 2
    Endpoint: 0x01 (1 OUT) (ASYNC)
    Rates: 44100, 48000, 96000, 192000
    Bits: 24
";
        let fmt = parse_stream_playback_format(s24_only).unwrap();
        assert_eq!(
            fmt,
            PlaybackFormat {
                format: "S24_3LE".into(),
                channels: 2,
                rate: 48_000,
            }
        );
        assert!(fmt.supports_direct_softvol());

        let continuous = "\
Generic USB Speaker at usb-ff300000.usb-1, full speed : USB Audio

Playback:
  Status: Stop
  Interface 1
    Altset 1
    Format: S16_LE
    Channels: 1
    Rates: 8000 - 44100 (continuous)
";
        assert_eq!(
            parse_stream_playback_format(continuous),
            Some(PlaybackFormat {
                format: "S16_LE".into(),
                channels: 1,
                rate: 44_100,
            })
        );

        // Capture-only stream produces None even if Capture has S16_LE.
        let capture_only = "\
USB Webcam at usb-ff300000.usb-1, high speed : USB Audio

Capture:
  Status: Stop
  Interface 3
    Altset 1
    Format: S16_LE
    Channels: 1
    Rates: 48000
";
        assert_eq!(parse_stream_playback_format(capture_only), None);

        // Unsupported format (e.g. DSD_U32_BE only) returns None so caller falls back to plughw.
        let unsupported = "\
Exotic DAC at usb-ff300000.usb-1, high speed : USB Audio

Playback:
  Status: Stop
  Interface 1
    Altset 1
    Format: DSD_U32_BE
    Channels: 2
    Rates: 48000
";
        assert_eq!(parse_stream_playback_format(unsupported), None);
    }

    #[test]
    fn choose_playback_card_preserves_existing_and_ipc_key_stays_in_range() {
        let a = UsbAudioCard {
            card: 1,
            id: "Audio".into(),
            usbid: "3302:29e3".into(),
            name: "USB Audio".into(),
            playback_device: 0,
            capture_device: None,
            dmix_format: Some(PlaybackFormat {
                format: "S16_LE".into(),
                channels: 2,
                rate: 48_000,
            }),
        };
        let b = UsbAudioCard {
            card: 2,
            id: "DAC".into(),
            usbid: "05ac:110a".into(),
            name: "USB-C to 3.5mm Headphone Jack Adapter".into(),
            playback_device: 0,
            capture_device: Some(0),
            dmix_format: Some(PlaybackFormat {
                format: "S24_3LE".into(),
                channels: 2,
                rate: 48_000,
            }),
        };
        let list = [a.clone(), b.clone()];
        assert_eq!(choose_playback_card(&list, None), Some(a.clone()));
        assert_eq!(
            choose_playback_card(&list, Some((2, "05ac:110a"))),
            Some(b.clone())
        );
        assert_eq!(
            choose_playback_card(&list, Some((3, "dead:beef"))),
            Some(a.clone())
        );

        let ka = a.dmix_ipc_key(a.dmix_format.as_ref().unwrap());
        let kb = b.dmix_ipc_key(b.dmix_format.as_ref().unwrap());
        assert!((5000..6000).contains(&ka));
        assert!((5000..6000).contains(&kb));
        assert_ne!(ka, kb);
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

        // Case 2: internal H616 codec probes first as card0, HDMI probes second as card1.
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

        // Case 3: only HDMI exists -> still falls back to HDMI rather than None.
        let hdmi_only = base.join("hdmi-only");
        fs::create_dir_all(hdmi_only.join("card0/pcm0p")).unwrap();
        fs::write(hdmi_only.join("card0/id"), "allwinnerhdmi\n").unwrap();
        assert_eq!(onboard_card_from(&hdmi_only), Some(0));

        let _ = fs::remove_dir_all(&base);
    }
}
