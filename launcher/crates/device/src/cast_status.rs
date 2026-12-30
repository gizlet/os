//! What `gizlet-castd` says of the screen or sound it casts, in `/run/gizlet/cast-status.json`:
//! where to, how, and whether it plays the sound. The volume and the apps' host broker ask this,
//! which takes none of the cast's own code.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CastProtocol {
    AirPlay1,
    AirPlay2,
}

/// Active AirPlay streaming mode:
/// - `Screen`: H.264 screen mirroring + synchronized ALAC audio (Settings → Display).
/// - `Audio`: Audio-only streaming with no screen capture (Settings → Sound).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CastMode {
    #[default]
    Screen,
    Audio,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CastQuality {
    /// 512x384 @ 25 fps (1200 kbps): default on R36MAX2, keeps 3D gameplay at full clock.
    #[default]
    Smooth,
    /// 640x480 @ 30 fps (1800 kbps): sharper text/2D games.
    Standard,
}

impl CastQuality {
    pub fn dimensions(self) -> (usize, usize) {
        match self {
            CastQuality::Smooth => (512, 384),
            CastQuality::Standard => (640, 480),
        }
    }

    pub fn fps(self) -> u32 {
        match self {
            CastQuality::Smooth => 25,
            CastQuality::Standard => 30,
        }
    }

    pub fn kbps(self) -> u32 {
        match self {
            CastQuality::Smooth => 1200,
            CastQuality::Standard => 1800,
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            CastQuality::Smooth => CastQuality::Standard,
            CastQuality::Standard => CastQuality::Smooth,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CastAudioMode {
    #[default]
    TvOnly,
    Both,
}

impl CastAudioMode {
    pub fn toggle(self) -> Self {
        match self {
            CastAudioMode::TvOnly => CastAudioMode::Both,
            CastAudioMode::Both => CastAudioMode::TvOnly,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CastDevice {
    pub id: String,
    pub name: String,
    pub address: String,
    pub port: u16,
    #[serde(default)]
    pub raop_port: Option<u16>,
    #[serde(default)]
    pub model: String,
    pub protocol: CastProtocol,
    #[serde(default)]
    pub requires_pin: bool,
    #[serde(default = "default_true")]
    pub supports_screen: bool,
    #[serde(default = "default_true")]
    pub supports_audio: bool,
    #[serde(default)]
    pub raop_codecs: u8,
    #[serde(default)]
    pub raop_encryption: u8,
    #[serde(default)]
    pub acl_restricted: bool,
}

impl CastDevice {
    /// Port to connect to for audio-only streaming: prefers the advertised
    /// `_raop._tcp` port for AirPlay 1 receivers (which may differ from the
    /// `_airplay._tcp` port), and the primary AirPlay port for AirPlay 2.
    pub fn audio_port(&self) -> u16 {
        match self.protocol {
            CastProtocol::AirPlay1 => self.raop_port.unwrap_or(self.port),
            CastProtocol::AirPlay2 => self.port,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CastPhase {
    #[default]
    Idle,
    Connecting,
    PinRequired,
    Casting,
    Reconnecting,
    Error,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CastStatus {
    pub pid: u32,
    pub phase: CastPhase,
    #[serde(default)]
    pub mode: CastMode,
    #[serde(default)]
    pub device: Option<CastDevice>,
    #[serde(default)]
    pub quality: CastQuality,
    #[serde(default)]
    pub audio_mode: CastAudioMode,
    #[serde(default)]
    pub audio_supported: bool,
    #[serde(default)]
    pub audio_active: bool,
    #[serde(default)]
    pub rga_active: bool,
    #[serde(default)]
    pub error: Option<String>,
}

impl CastStatus {
    pub fn is_active(&self) -> bool {
        matches!(
            self.phase,
            CastPhase::Connecting | CastPhase::PinRequired | CastPhase::Casting | CastPhase::Reconnecting
        )
    }

    pub fn is_casting(&self) -> bool {
        matches!(self.phase, CastPhase::Casting | CastPhase::Reconnecting)
    }

    pub fn is_screen_casting(&self) -> bool {
        self.is_casting() && self.mode == CastMode::Screen
    }

    pub fn is_audio_casting(&self) -> bool {
        self.is_casting() && self.mode == CastMode::Audio
    }

    pub fn active_audio_name(&self) -> Option<&str> {
        if self.is_casting() && self.audio_active {
            self.device.as_ref().map(|d| d.name.as_str())
        } else {
            None
        }
    }
}

pub fn status_path(prefix: &Path) -> PathBuf {
    gizlet_base::paths::run_dir(prefix).join("cast-status.json")
}

/// Reads the live status written by `gizlet-castd`, returning `None` if the
/// daemon is not running.
pub fn read_status(prefix: &Path) -> Option<CastStatus> {
    let status: CastStatus = fs::read(status_path(prefix))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())?;
    gizlet_base::process::alive(status.pid).then_some(status)
}

/// Returns the active cast target name when `gizlet-castd` is actively
/// capturing system audio over PipeWire.
pub fn active_audio_device(prefix: &Path) -> Option<String> {
    read_status(prefix).and_then(|s| s.active_audio_name().map(str::to_string))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_presets_match_verified_r36max2_profiles() {
        assert_eq!(CastQuality::Smooth.dimensions(), (512, 384));
        assert_eq!(CastQuality::Smooth.fps(), 25);
        assert_eq!(CastQuality::Standard.dimensions(), (640, 480));
        assert_eq!(CastQuality::Standard.fps(), 30);
        assert_eq!(CastQuality::Smooth.toggle(), CastQuality::Standard);
    }
}
