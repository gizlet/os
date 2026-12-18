//! Where ALSA's default sound goes: `/run/gizlet-asound.conf`, which
//! `/etc/asound.conf` links to.
//!
//! Every program on Gizlet OS plays through the default PCM, so several can
//! play at once: a game and the music an app plays in the background.
//!
//! - Onboard (the speaker or the headphone jack): ALSA's `dmix` on the onboard
//!   card (normally card 0). [`onboard`] / [`onboard_for`] is written whenever
//!   nothing else routes sound, and replaces the old way of deleting the file.
//! - USB audio (an OTG USB-C headset, DAC, or speaker): ALSA's `dmix` on the
//!   USB card using a hardware-supported format/rate probed from
//!   `/proc/asound/cardN/streamD` (or direct `plughw` if the device advertises
//!   no `dmix`-compatible format), with optional ALSA `softvol` when the DAC
//!   exposes no hardware playback volume mixer.
//! - A Bluetooth speaker: BlueALSA takes one program per PCM, so when the
//!   system UI service can bridge, programs mix in a `dmix` on the third
//!   loopback substream ([`bluetooth_bridged`]) and the service forwards it to the
//!   speaker with `alsaloop`. Otherwise the route points straight at the
//!   speaker ([`crate::bluetooth::asound_conf_content`]), one program at a
//!   time, as before.
//! - Casting writes its own route (`crate::cast::audio`), whose onboard half is
//!   the same `dmix` as [`onboard`], so programs already playing share it.
//!
//! Programs read the route when they open their sound device. Runtime 1's
//! raylib and flutter-pi open it again when the system UI service sends
//! `output` after the route changes.

use std::fs;
use std::path::Path;

use crate::bluetooth::AtvvMicRoute;
use crate::usb_audio::UsbAudioCard;

/// The onboard `dmix`'s shared-memory key; casting's onboard half uses it too.
pub const ONBOARD_IPC_KEY: u32 = 4097;
/// The rate every onboard/bridge route mixes at: casting needs it for the
/// loopback, and the onboard half of a cast must match the onboard route to
/// share it.
pub const RATE: u32 = 44100;
/// The loopback substream the Bluetooth bridge uses; casting uses 0 and the
/// Bluetooth remote's voice mic 1.
pub const BRIDGE_SUBDEVICE: u32 = 2;
/// Marker of an onboard route.
pub const ONBOARD_MARKER: &str = "# Written by Gizlet OS: sound goes to the speaker or the headphone jack, mixed.";
/// Marker of a USB audio route.
pub const USB_MARKER: &str = "# Written by Gizlet OS: sound goes to USB audio";
/// The marker of a bridged Bluetooth route.
pub const BRIDGE_MARKER: &str = "# Written by gizlet-system-ui: sound goes to a Bluetooth speaker through alsaloop,";
/// ALSA simple mixer element name exposed by `softvol` for pure-digital USB
/// DACs that have no hardware playback volume control.
pub const USB_SOFTVOL_CONTROL: &str = "Gizlet USB";
/// Raw ALSA control name written into `softvol.control.name`; the `Playback
/// Volume` suffix makes `alsa-lib`'s simple mixer expose it as [`USB_SOFTVOL_CONTROL`]
/// with `pvolume` capability.
pub const USB_SOFTVOL_CTL_NAME: &str = "Gizlet USB Playback Volume";
/// ALSA simple mixer element name exposed by `gizlet_boost` for onboard speaker boost.
pub const ONBOARD_SOFTVOL_CONTROL: &str = "Gizlet Boost";
/// Raw ALSA control name registered by `gizlet_boost`.
pub const ONBOARD_SOFTVOL_CTL_NAME: &str = "Gizlet Boost Playback Volume";
/// Minimum attenuation (dB) on the onboard `gizlet_boost` element; keeps `0.0 dB`
/// at an exact integer step so newly created controls initialize at unity gain.
pub const ONBOARD_SOFTVOL_MIN_DB: f32 = -12.0;
/// Maximum positive digital boost (dB) applied to onboard speaker playback.
pub const ONBOARD_SOFTVOL_MAX_DB: f32 = 8.0;
/// Discrete steps across `ONBOARD_SOFTVOL_MIN_DB..=ONBOARD_SOFTVOL_MAX_DB`
/// (`0..=100` -> exact `0.2 dB/step`, `0.0 dB` at step `60`).
pub const ONBOARD_SOFTVOL_RESOLUTION: u32 = 101;
/// Relative path under Runtime 1 to the dynamics-limited speaker boost PCM plugin.
pub const GIZLET_BOOST_PLUGIN_REL: &str = "lib/alsa-lib/libasound_module_pcm_gizlet_boost.so";
const ROOTFS_GIZLET_BOOST_PLUGIN: &str = "/usr/lib/aarch64-linux-gnu/alsa-lib/libasound_module_pcm_gizlet_boost.so";

/// Metadata describing an active USB Audio route parsed from
/// `/run/gizlet-asound.conf`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbRoute {
    pub card: u32,
    pub device: u32,
    pub usbid: String,
    pub name: String,
    pub softvol: bool,
}

/// The onboard `dmix` definition named NAME, shared by every route that
/// plays on card 0.
pub fn onboard_dmix(name: &str) -> String {
    onboard_dmix_for(name, 0)
}

/// The onboard `dmix` definition named NAME on the discovered onboard ALSA card.
pub fn onboard_dmix_for(name: &str, card: u32) -> String {
    format!(
        "pcm.{name} {{\n\
         \x20   type dmix\n\
         \x20   ipc_key {ONBOARD_IPC_KEY}\n\
         \x20   ipc_perm 0666\n\
         \x20   slave {{\n\
         \x20       pcm \"hw:{card},0\"\n\
         \x20       rate {RATE}\n\
         \x20       channels 2\n\
         \x20       format S16_LE\n\
         \x20       period_size 512\n\
         \x20       buffer_size 4096\n\
         \x20   }}\n\
         }}\n"
    )
}

/// Returns whether the dynamics-limited `gizlet_boost` ALSA PCM plugin is
/// available to processes reading `/run/gizlet-asound.conf`.
///
/// Checking before emitting `type gizlet_boost` keeps pre-plugin OTA bases and
/// runtimes working on plain `dmix` without failing PCM open or hard-clipping.
pub fn has_gizlet_boost_plugin() -> bool {
    if let Some(dir) = std::env::var_os("ALSA_CONFIG_DIR") {
        let Some(active_rt) = Path::new(&dir).parent().and_then(Path::parent) else {
            return false;
        };
        if !active_rt.join(GIZLET_BOOST_PLUGIN_REL).is_file() {
            return false;
        }
        // Keep shared `/run/gizlet-asound.conf` compatible if a retained
        // process is still running against a pre-plugin Runtime 1 mount.
        if cfg!(feature = "gizlet-os") {
            for p in [
                crate::profiles::system_device_path("runtime/1"),
                crate::profiles::system_device_path("runtime/1-current"),
            ] {
                if p.is_dir() && !p.join(GIZLET_BOOST_PLUGIN_REL).is_file() {
                    return false;
                }
            }
        }
        return Path::new(ROOTFS_GIZLET_BOOST_PLUGIN).is_file();
    }
    Path::new(ROOTFS_GIZLET_BOOST_PLUGIN).is_file()
}

fn onboard_boost_for(name: &str, slave: &str, card: u32) -> String {
    format!(
        "pcm.{name} {{\n\
         \x20   type gizlet_boost\n\
         \x20   slave.pcm \"{slave}\"\n\
         \x20   card {card}\n\
         \x20   control \"{ONBOARD_SOFTVOL_CTL_NAME}\"\n\
         }}\n"
    )
}

/// The route for the speaker and the headphone jack on card 0.
pub fn onboard() -> String {
    onboard_for(0)
}

/// The route for the speaker and the headphone jack on `card`.
pub fn onboard_for(card: u32) -> String {
    onboard_for_boost(card, has_gizlet_boost_plugin())
}

/// Renders the onboard route for `card`, inserting `gizlet_boost` only when
/// `boost` is enabled.
pub fn onboard_for_boost(card: u32, boost: bool) -> String {
    let dmix = onboard_dmix_for("gizlet_onboard", card);
    let (boost_block, slave) = if boost {
        (
            onboard_boost_for("gizlet_onboard_vol", "gizlet_onboard", card),
            "gizlet_onboard_vol",
        )
    } else {
        (String::new(), "gizlet_onboard")
    };
    format!(
        "{ONBOARD_MARKER}\n\
         {dmix}\
         {boost_block}\
         pcm.!default {{\n\
         \x20   type plug\n\
         \x20   slave.pcm \"{slave}\"\n\
         }}\n\
         ctl.!default {{\n\
         \x20   type hw\n\
         \x20   card {card}\n\
         }}\n"
    )
}

/// Renders the onboard route, optionally combining an ATVV wireless microphone.
pub fn onboard_with_mic(card: u32, mic: Option<&AtvvMicRoute>) -> String {
    onboard_with_mic_boost(card, mic, has_gizlet_boost_plugin())
}

/// Renders the onboard route (with optional ATVV wireless microphone), inserting
/// `gizlet_boost` only when `boost` is enabled.
pub fn onboard_with_mic_boost(card: u32, mic: Option<&AtvvMicRoute>, boost: bool) -> String {
    match mic {
        Some(mic) => {
            let sub = mic.substream;
            let local = onboard_dmix_for("gizlet_local_dmix", card);
            let (boost_block, play_slave) = if boost {
                (
                    onboard_boost_for("gizlet_local_vol", "gizlet_local_dmix", card),
                    "gizlet_local_vol",
                )
            } else {
                (String::new(), "gizlet_local_dmix")
            };
            format!(
                "# Written by the Gizlet Launcher: sound captures from ATVV microphone.\n\
                 {local}\
                 {boost_block}\
                 pcm.gizlet_local_play {{\n\
                     type plug\n\
                     slave.pcm \"{play_slave}\"\n\
                 }}\n\
                 pcm.!default {{\n\
                     type asym\n\
                     playback.pcm \"gizlet_local_play\"\n\
                     capture.pcm \"plughw:Loopback,1,{sub}\"\n\
                 }}\n\
                 ctl.!default {{\n\
                     type hw\n\
                     card {card}\n\
                 }}\n",
            )
        }
        None => onboard_for_boost(card, boost),
    }
}

/// Renders `/run/gizlet-asound.conf` routing default sound to an attached USB
/// Audio playback card.
///
/// Uses `dmix` with the hardware-supported `(format, channels, rate)` probed
/// from `/proc/asound/cardN/streamD` (aligned to 20 ms / 80 ms USB periods) so
/// multiple apps mix concurrently, falling back to `plughw` only when the
/// device exposes no `dmix`-compatible format. When `softvol` is true (pure
/// digital DACs without a hardware playback mixer), wraps playback in an ALSA
/// `softvol` control (`Gizlet USB`) so volume keys and Settings work normally.
pub fn usb(card: &UsbAudioCard, softvol: bool, mic: Option<&AtvvMicRoute>) -> String {
    let clean_name: String = card
        .name
        .chars()
        .filter(|c| *c != '\n' && *c != '\r')
        .collect();
    let softvol_flag = if softvol { 1 } else { 0 };
    let mut out = format!(
        "{USB_MARKER} card={} dev={} id={} softvol={softvol_flag} name={clean_name}\n",
        card.card, card.playback_device, card.usbid
    );

    let base_pcm = if let Some(fmt) = &card.dmix_format {
        let key = card.dmix_ipc_key(fmt);
        out.push_str(&format!(
            "pcm.gizlet_usb_mix {{\n\
             \x20   type dmix\n\
             \x20   ipc_key {key}\n\
             \x20   ipc_perm 0666\n\
             \x20   slave {{\n\
             \x20       pcm \"hw:{},{}\"\n\
             \x20       rate {}\n\
             \x20       channels {}\n\
             \x20       format {}\n\
             \x20       period_time 20000\n\
             \x20       buffer_time 80000\n\
             \x20   }}\n\
             }}\n",
            card.card, card.playback_device, fmt.rate, fmt.channels, fmt.format
        ));
        "gizlet_usb_mix".to_string()
    } else {
        format!("plughw:{},{}", card.card, card.playback_device)
    };

    let play_target = if softvol {
        let softvol_slave = match &card.dmix_format {
            Some(fmt) if !fmt.supports_direct_softvol() => {
                out.push_str(&format!(
                    "pcm.gizlet_usb_pre {{\n\
                     \x20   type plug\n\
                     \x20   slave.pcm \"{base_pcm}\"\n\
                     }}\n"
                ));
                "gizlet_usb_pre".to_string()
            }
            _ => base_pcm,
        };
        let ctl_count = match &card.dmix_format {
            Some(fmt) if fmt.channels == 1 => 1,
            _ => 2,
        };
        out.push_str(&format!(
            "pcm.gizlet_usb_vol {{\n\
             \x20   type softvol\n\
             \x20   slave.pcm \"{softvol_slave}\"\n\
             \x20   control {{\n\
             \x20       name \"{USB_SOFTVOL_CTL_NAME}\"\n\
             \x20       card {}\n\
             \x20       count {ctl_count}\n\
             \x20   }}\n\
             \x20   min_dB -40.0\n\
             \x20   max_dB 0.0\n\
             }}\n",
            card.card
        ));
        "gizlet_usb_vol".to_string()
    } else {
        base_pcm
    };

    let capture_pcm = if let Some(atvv) = mic {
        Some(format!("plughw:Loopback,1,{}", atvv.substream))
    } else {
        card.capture_device
            .map(|cap_dev| format!("plughw:{},{cap_dev}", card.card))
    };

    if let Some(cap) = capture_pcm {
        out.push_str(&format!(
            "pcm.gizlet_usb_play {{\n\
             \x20   type plug\n\
             \x20   slave.pcm \"{play_target}\"\n\
             }}\n\
             pcm.!default {{\n\
             \x20   type asym\n\
             \x20   playback.pcm \"gizlet_usb_play\"\n\
             \x20   capture.pcm \"{cap}\"\n\
             }}\n"
        ));
    } else {
        out.push_str(&format!(
            "pcm.!default {{\n\
             \x20   type plug\n\
             \x20   slave.pcm \"{play_target}\"\n\
             }}\n"
        ));
    }

    out.push_str(&format!(
        "ctl.!default {{\n\
         \x20   type hw\n\
         \x20   card {}\n\
         }}\n",
        card.card
    ));
    out
}

/// Parses a USB Audio route header written by [`usb`].
pub fn parse_usb_route(text: &str) -> Option<UsbRoute> {
    let first = text.lines().next()?;
    let rest = first.strip_prefix(USB_MARKER)?.trim_start();
    let (meta, name) = match rest.split_once(" name=") {
        Some((m, n)) => (m, n.trim().to_string()),
        None => (rest, String::new()),
    };
    let mut card = None;
    let mut device = 0u32;
    let mut usbid = None;
    let mut softvol = false;
    for tok in meta.split_whitespace() {
        if let Some(v) = tok.strip_prefix("card=") {
            card = v.parse::<u32>().ok();
        } else if let Some(v) = tok.strip_prefix("dev=") {
            if let Ok(d) = v.parse::<u32>() {
                device = d;
            }
        } else if let Some(v) = tok.strip_prefix("id=") {
            if !v.is_empty() {
                usbid = Some(v.to_ascii_lowercase());
            }
        } else if let Some(v) = tok.strip_prefix("softvol=") {
            softvol = v == "1" || v.eq_ignore_ascii_case("true");
        }
    }
    Some(UsbRoute {
        card: card?,
        device,
        usbid: usbid?,
        name,
        softvol,
    })
}

/// The ALSA device programs play into while the bridge forwards to MAC.
pub fn bridge_playback() -> String {
    format!("hw:Loopback,0,{BRIDGE_SUBDEVICE}")
}

/// The ALSA device the bridge captures from.
pub fn bridge_capture() -> String {
    format!("hw:Loopback,1,{BRIDGE_SUBDEVICE}")
}

/// The BlueALSA device the bridge plays to.
pub fn bluealsa_device(mac: &str) -> String {
    format!("bluealsa:DEV={},PROFILE=a2dp", mac.to_ascii_uppercase())
}

/// The route while the system UI service bridges to the Bluetooth speaker MAC.
/// It still names the speaker (`DEV=`), so the volume keys and the Launcher
/// find it as they find a direct route.
pub fn bluetooth_bridged(mac: &str) -> String {
    let mac = mac.to_ascii_uppercase();
    format!(
        "{BRIDGE_MARKER} bluealsa:DEV={mac},PROFILE=a2dp\n\
         pcm.gizlet_bridge {{\n\
         \x20   type dmix\n\
         \x20   ipc_key 4098\n\
         \x20   ipc_perm 0666\n\
         \x20   slave {{\n\
         \x20       pcm \"{}\"\n\
         \x20       rate {RATE}\n\
         \x20       channels 2\n\
         \x20       format S16_LE\n\
         \x20       period_size 512\n\
         \x20       buffer_size 4096\n\
         \x20   }}\n\
         }}\n\
         pcm.!default {{\n\
         \x20   type plug\n\
         \x20   slave.pcm \"gizlet_bridge\"\n\
         }}\n\
         ctl.!default \"bluealsa\"\n",
        bridge_playback()
    )
}

/// What a route file routes to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// Missing (older Launchers deleted it) or written for onboard sound.
    Onboard,
    /// Routed to an attached USB Audio playback device.
    Usb(UsbRoute),
    /// Straight to the speaker MAC: one program at a time.
    Bluetooth(String),
    /// To the speaker MAC through the bridge.
    Bridged(String),
    /// Casting owns the route.
    Cast,
    /// Something else wrote it.
    Other,
}

/// Reads a route file's text; `None` for a missing file.
pub fn read(text: Option<&str>) -> Route {
    let Some(text) = text else { return Route::Onboard };
    if crate::cast::audio::is_cast_asound_conf(text) {
        return Route::Cast;
    }
    if let Some(mac) = crate::bluetooth::parse_asound_conf_mac(text) {
        return if text.starts_with(BRIDGE_MARKER) { Route::Bridged(mac) } else { Route::Bluetooth(mac) };
    }
    if let Some(usb) = parse_usb_route(text) {
        return Route::Usb(usb);
    }
    if text.starts_with(ONBOARD_MARKER)
        || text.starts_with("# Written by the Gizlet Launcher: sound captures from ATVV microphone.")
        || text.trim().is_empty()
    {
        return Route::Onboard;
    }
    Route::Other
}

/// Reads the live route from `/run/gizlet-asound.conf`.
pub fn read_file() -> Route {
    read_at(Path::new(crate::bluetooth::ASOUND_CONF))
}

/// Reads a route from a specific path.
pub fn read_at(path: &Path) -> Route {
    let text = fs::read_to_string(path).ok();
    read(text.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb_audio::PlaybackFormat;

    #[test]
    fn the_onboard_route_mixes_on_card_0() {
        let boosted = onboard_for_boost(0, true);
        assert!(boosted.contains("type dmix") && boosted.contains("pcm \"hw:0,0\"") && boosted.contains("ipc_perm 0666"));
        assert!(boosted.contains(&format!("ipc_key {ONBOARD_IPC_KEY}")) && boosted.contains("rate 44100"));
        assert!(boosted.contains("pcm.gizlet_onboard_vol") && boosted.contains("type gizlet_boost"));
        assert!(!boosted.contains("type softvol") && !boosted.contains("max_dB"));
        assert!(boosted.contains("slave.pcm \"gizlet_onboard\""));
        assert!(boosted.contains(&format!("control \"{ONBOARD_SOFTVOL_CTL_NAME}\"")));
        assert!(boosted.contains("pcm.!default") && boosted.contains("slave.pcm \"gizlet_onboard_vol\""));
        assert_eq!(read(Some(&boosted)), Route::Onboard);
        assert_eq!(read(None), Route::Onboard);

        let fallback = onboard_for_boost(1, false);
        assert!(fallback.contains("pcm \"hw:1,0\""));
        assert!(fallback.contains("slave.pcm \"gizlet_onboard\""));
        assert!(!fallback.contains("gizlet_boost") && !fallback.contains("softvol"));
        assert_eq!(read(Some(&fallback)), Route::Onboard);

        let card1 = onboard_for_boost(1, true);
        assert!(card1.contains("pcm \"hw:1,0\""));
        assert!(card1.contains("card 1"));
        assert_eq!(read(Some(&card1)), Route::Onboard);

        let mic = AtvvMicRoute { mac: "11:22:33:44:55:66".into(), name: "Remote".into(), substream: 1 };
        let with_mic = onboard_with_mic_boost(1, Some(&mic), true);
        assert!(with_mic.contains("pcm.gizlet_local_vol") && with_mic.contains("type gizlet_boost"));
        assert!(with_mic.contains("slave.pcm \"gizlet_local_dmix\""));
        assert!(with_mic.contains("slave.pcm \"gizlet_local_vol\""));
        assert_eq!(read(Some(&with_mic)), Route::Onboard);

        let mic_fallback = onboard_with_mic_boost(1, Some(&mic), false);
        assert!(!mic_fallback.contains("gizlet_boost"));
        assert!(mic_fallback.contains("slave.pcm \"gizlet_local_dmix\""));
        assert_eq!(read(Some(&mic_fallback)), Route::Onboard);
    }

    #[test]
    fn the_bridged_route_still_names_the_speaker() {
        let text = bluetooth_bridged("aa:bb:cc:dd:ee:ff");
        assert_eq!(crate::bluetooth::parse_asound_conf_mac(&text).as_deref(), Some("AA:BB:CC:DD:EE:FF"));
        assert_eq!(read(Some(&text)), Route::Bridged("AA:BB:CC:DD:EE:FF".into()));
        assert!(text.contains("pcm \"hw:Loopback,0,2\""));
        let direct = crate::bluetooth::asound_conf_content("aa:bb:cc:dd:ee:ff");
        assert_eq!(read(Some(&direct)), Route::Bluetooth("AA:BB:CC:DD:EE:FF".into()));
        assert_eq!(bluealsa_device("aa:bb:cc:dd:ee:ff"), "bluealsa:DEV=AA:BB:CC:DD:EE:FF,PROFILE=a2dp");
        assert_eq!(bridge_capture(), "hw:Loopback,1,2");
    }

    #[test]
    fn casting_shares_the_onboard_mix() {
        let both = crate::cast::audio::asound_conf_content("TV", crate::cast::CastAudioMode::Both);
        assert!(both.contains(&onboard_dmix("gizlet_cast_local")), "the cast's onboard half is the onboard dmix");
        assert_eq!(read(Some(&both)), Route::Cast);
        assert_eq!(read(Some("pcm.!default \"hw:1\"\n")), Route::Other);
    }

    #[test]
    fn renders_and_parses_usb_audio_routes_with_dmix_softvol_and_mic() {
        let card = UsbAudioCard {
            card: 1,
            id: "Audio".into(),
            usbid: "3302:29e3".into(),
            name: "Moondrop USB Audio".into(),
            playback_device: 0,
            capture_device: Some(0),
            dmix_format: Some(PlaybackFormat {
                format: "S16_LE".into(),
                channels: 2,
                rate: 48_000,
            }),
        };
        let text = usb(&card, false, None);
        assert!(text.contains("type dmix"));
        assert!(text.contains("pcm \"hw:1,0\""));
        assert!(text.contains("rate 48000"));
        assert!(text.contains("format S16_LE"));
        assert!(text.contains("period_time 20000"));
        assert!(text.contains("buffer_time 80000"));
        assert!(text.contains("type asym"));
        assert!(text.contains("capture.pcm \"plughw:1,0\""));
        assert!(text.contains("card 1"));
        assert!(!text.contains("type softvol"));
        assert_eq!(
            read(Some(&text)),
            Route::Usb(UsbRoute {
                card: 1,
                device: 0,
                usbid: "3302:29e3".into(),
                name: "Moondrop USB Audio".into(),
                softvol: false,
            })
        );

        // Pure digital DAC (no hw mixer) + no capture device + ATVV mic override
        let dac = UsbAudioCard {
            card: 2,
            id: "DAC".into(),
            usbid: "05ac:110a".into(),
            name: "Apple USB-C = DAC".into(),
            playback_device: 0,
            capture_device: None,
            dmix_format: Some(PlaybackFormat {
                format: "S24_LE".into(),
                channels: 2,
                rate: 48_000,
            }),
        };
        let mic = AtvvMicRoute { mac: "11:22:33:44:55:66".into(), name: "Remote".into(), substream: 1 };
        let soft = usb(&dac, true, Some(&mic));
        assert!(soft.contains("pcm.gizlet_usb_pre"));
        assert!(soft.contains("type softvol"));
        assert!(soft.contains(&format!("name \"{USB_SOFTVOL_CTL_NAME}\"")));
        assert!(soft.contains("count 2"));
        assert!(soft.contains("capture.pcm \"plughw:Loopback,1,1\""));
        assert_eq!(
            read(Some(&soft)),
            Route::Usb(UsbRoute {
                card: 2,
                device: 0,
                usbid: "05ac:110a".into(),
                name: "Apple USB-C = DAC".into(),
                softvol: true,
            })
        );

        // Fallback to plughw when stream has no dmix-compatible format.
        let exotic = UsbAudioCard {
            card: 1,
            id: "Exotic".into(),
            usbid: "1234:5678".into(),
            name: "Exotic DAC".into(),
            playback_device: 1,
            capture_device: None,
            dmix_format: None,
        };
        let direct = usb(&exotic, false, None);
        assert!(!direct.contains("type dmix"));
        assert!(direct.contains("slave.pcm \"plughw:1,1\""));
        assert_eq!(
            read(Some(&direct)),
            Route::Usb(UsbRoute {
                card: 1,
                device: 1,
                usbid: "1234:5678".into(),
                name: "Exotic DAC".into(),
                softvol: false,
            })
        );
    }
}
