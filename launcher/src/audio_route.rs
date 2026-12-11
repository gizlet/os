//! Where ALSA's default sound goes: `/run/gizlet-asound.conf`, which
//! `/etc/asound.conf` links to.
//!
//! Every program on Gizlet OS plays through the default PCM, so several can
//! play at once: a game and the music an app plays in the background.
//!
//! - Onboard (the speaker or the headphone jack): ALSA's `dmix` on card 0.
//!   [`onboard`] is written whenever nothing else routes sound, and replaces
//!   the old way of deleting the file.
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

/// The onboard `dmix`'s shared-memory key; casting's onboard half uses it too.
pub const ONBOARD_IPC_KEY: u32 = 4097;
/// The rate every route mixes at: casting needs it for the loopback, and the
/// onboard half of a cast must match the onboard route to share it.
pub const RATE: u32 = 44100;
/// The loopback substream the Bluetooth bridge uses; casting uses 0 and the
/// Bluetooth remote's voice mic 1.
pub const BRIDGE_SUBDEVICE: u32 = 2;
/// The marker of a bridged Bluetooth route.
pub const BRIDGE_MARKER: &str = "# Written by gizlet-system-ui: sound goes to a Bluetooth speaker through alsaloop,";

/// The onboard `dmix` definition named NAME, shared by every route that
/// plays on card 0.
pub fn onboard_dmix(name: &str) -> String {
    format!(
        "pcm.{name} {{\n\
         \x20   type dmix\n\
         \x20   ipc_key {ONBOARD_IPC_KEY}\n\
         \x20   ipc_perm 0666\n\
         \x20   slave {{\n\
         \x20       pcm \"hw:0,0\"\n\
         \x20       rate {RATE}\n\
         \x20       channels 2\n\
         \x20       format S16_LE\n\
         \x20       period_size 512\n\
         \x20       buffer_size 4096\n\
         \x20   }}\n\
         }}\n"
    )
}

/// The route for the speaker and the headphone jack.
pub fn onboard() -> String {
    format!(
        "# Written by Gizlet OS: sound goes to the speaker or the headphone jack, mixed.\n\
         {}\
         pcm.!default {{\n\
         \x20   type plug\n\
         \x20   slave.pcm \"gizlet_onboard\"\n\
         }}\n\
         ctl.!default {{\n\
         \x20   type hw\n\
         \x20   card 0\n\
         }}\n",
        onboard_dmix("gizlet_onboard")
    )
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
    if text == onboard() || text.trim().is_empty() {
        return Route::Onboard;
    }
    Route::Other
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_onboard_route_mixes_on_card_0() {
        let text = onboard();
        assert!(text.contains("type dmix") && text.contains("pcm \"hw:0,0\"") && text.contains("ipc_perm 0666"));
        assert!(text.contains(&format!("ipc_key {ONBOARD_IPC_KEY}")) && text.contains("rate 44100"));
        assert!(text.contains("pcm.!default") && text.contains("slave.pcm \"gizlet_onboard\""));
        assert_eq!(read(Some(&text)), Route::Onboard);
        assert_eq!(read(None), Route::Onboard);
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
}
