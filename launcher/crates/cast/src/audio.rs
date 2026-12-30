//! PipeWire sink-monitor audio capture for AirPlay screen casting.
//!
//! - `CastAudioMode::TvOnly`: dynamically creates a high-priority
//!   `support.null-audio-sink` node (`gizlet_cast_sink`, `priority.session = 4000`)
//!   so WirePlumber moves all running game/app streams onto it, and captures
//!   its monitor (`44100 Hz`, stereo `S16_LE`). Dropping the capture destroys
//!   `gizlet_cast_sink` and WirePlumber seamlessly moves every stream back to
//!   the onboard / Bluetooth / USB sink.
//! - `CastAudioMode::Both`: opens a PipeWire sink-monitor capture stream
//!   attached to the current default sink so audio plays locally and streams
//!   to the TV simultaneously.

use gizlet_device::cast_status::CastAudioMode;
use std::sync::atomic::AtomicBool;

/// Returns whether the system-wide PipeWire daemon is ready for Cast audio capture.
pub fn audio_supported() -> bool {
    gizlet_device::pipewire::socket_ready()
}

/// Active PipeWire audio capture session for `gizlet-castd`.
pub struct CastAudioCapture {
    mode: CastAudioMode,
    #[cfg(target_os = "linux")]
    _null_sink: Option<gizlet_device::pipewire::linux::PwNullSink>,
    #[cfg(target_os = "linux")]
    stream: gizlet_device::pipewire::linux::PwCaptureStream,
}

impl CastAudioCapture {
    pub fn open(mode: CastAudioMode) -> Result<Self, String> {
        #[cfg(target_os = "linux")]
        {
            let (null_sink, target) = match mode {
                CastAudioMode::TvOnly => {
                    let sink = gizlet_device::pipewire::linux::PwNullSink::create(
                        gizlet_device::pipewire::CAST_NULL_SINK_NAME,
                        "Gizlet Cast Audio",
                        4000,
                    )?;
                    (Some(sink), Some(gizlet_device::pipewire::CAST_NULL_SINK_NAME))
                }
                CastAudioMode::Both => (None, None),
            };
            let stream = gizlet_device::pipewire::linux::PwCaptureStream::open(target)?;
            Ok(Self {
                mode,
                _null_sink: null_sink,
                stream,
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            Ok(Self { mode })
        }
    }

    pub fn mode(&self) -> CastAudioMode {
        self.mode
    }

    /// Reads up to `frames` stereo `S16_LE` frames (`buf.len() >= frames * 4`),
    /// waking within ~40 ms whenever `stop` is raised or the graph is idle.
    pub fn read_frames(
        &mut self,
        buf: &mut [u8],
        frames: usize,
        stop: &AtomicBool,
    ) -> Result<usize, i32> {
        #[cfg(target_os = "linux")]
        {
            self.stream.read_frames(buf, frames, stop)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (buf, frames, stop);
            std::thread::sleep(std::time::Duration::from_millis(40));
            Ok(0)
        }
    }
}

/// Scales signed 16-bit little-endian stereo PCM samples in place by `gain`
/// (`0.0` = digital silence/mute, `1.0` = unity pass-through).
pub fn scale_pcm_s16le(pcm: &mut [u8], gain: f32) {
    let g = gain.clamp(0.0, 1.0);
    if g <= 0.0 {
        pcm.fill(0);
        return;
    }
    if (g - 1.0).abs() < 1e-4 {
        return;
    }
    for sample in pcm.chunks_exact_mut(2) {
        let s = i16::from_le_bytes([sample[0], sample[1]]);
        let scaled = (f32::from(s) * g)
            .round()
            .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
        sample.copy_from_slice(&scaled.to_le_bytes());
    }
}

/// Converts a perceptual UI volume level (`0.0..=1.0`) to a linear PCM gain
/// (`0.0..=1.0`, matching PipeWire's cubic perceptual taper).
pub fn volume_level_to_gain(level: f32) -> f32 {
    gizlet_device::pipewire::slider_to_pw_linear(level)
}

/// Converts a perceptual UI volume level (`0.0..=1.0`) to an AirPlay
/// `SET_PARAMETER volume` decibel value (`-144.0` muted, `-30.0..=0.0` audible).
pub fn level_to_airplay_db(level: f32) -> f32 {
    let v = if level.is_finite() { level.clamp(0.0, 1.0) } else { 0.5 };
    if v <= 0.0 {
        -144.0
    } else {
        -30.0 + 30.0 * v
    }
}

/// Tracks the live system volume so hardware volume keys and `Settings → Sound`
/// attenuate and mute cast audio sent to the receiver without spawning `amixer`.
pub struct SystemVolumeTracker {
    #[cfg(target_os = "linux")]
    mixer: Option<gizlet_device::audio_volume::AudioVolume>,
    #[cfg(target_os = "linux")]
    prefix: std::path::PathBuf,
    #[cfg(target_os = "linux")]
    last_tuning_check: Option<std::time::Instant>,
    #[cfg(target_os = "linux")]
    last_tuning_stamp: Option<TuningFileStamp>,
    last_level: f32,
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TuningFileStamp {
    modified: Option<std::time::SystemTime>,
    len: u64,
}

#[cfg(any(target_os = "linux", test))]
fn read_tuning_file_stamp(path: &std::path::Path) -> Option<TuningFileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(TuningFileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    })
}

impl Default for SystemVolumeTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemVolumeTracker {
    pub fn new() -> Self {
        #[cfg(target_os = "linux")]
        let prefix = gizlet_base::paths::prefix();
        #[cfg(target_os = "linux")]
        let last_tuning_stamp = read_tuning_file_stamp(&gizlet_device::audio_tuning::audio_tuning_path(&prefix));
        #[cfg(target_os = "linux")]
        let mixer = gizlet_device::audio_volume::AudioVolume::detect().ok();
        Self {
            #[cfg(target_os = "linux")]
            mixer,
            #[cfg(target_os = "linux")]
            prefix,
            #[cfg(target_os = "linux")]
            last_tuning_check: Some(std::time::Instant::now()),
            #[cfg(target_os = "linux")]
            last_tuning_stamp,
            last_level: 0.7,
        }
    }

    #[cfg(target_os = "linux")]
    fn sync_tuning_if_changed(&mut self) {
        const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);
        let now = std::time::Instant::now();
        if self
            .last_tuning_check
            .is_some_and(|prev| now.duration_since(prev) < POLL_INTERVAL)
        {
            return;
        }
        self.last_tuning_check = Some(now);
        let path = gizlet_device::audio_tuning::audio_tuning_path(&self.prefix);
        let stamp = read_tuning_file_stamp(&path);
        if stamp != self.last_tuning_stamp {
            self.last_tuning_stamp = stamp;
            if let Some(m) = self.mixer.as_mut() {
                m.set_tuning(gizlet_device::audio_tuning::AudioTuning::load(&self.prefix));
            }
        }
    }

    /// Reads the live perceptual UI volume level (`0.0..=1.0`).
    pub fn read_level(&mut self) -> f32 {
        #[cfg(target_os = "linux")]
        {
            use gizlet_device::audio_volume::VolumeLevel;
            if self.mixer.is_none() {
                self.last_tuning_stamp =
                    read_tuning_file_stamp(&gizlet_device::audio_tuning::audio_tuning_path(&self.prefix));
                self.last_tuning_check = Some(std::time::Instant::now());
                self.mixer = gizlet_device::audio_volume::AudioVolume::detect().ok();
            } else {
                self.sync_tuning_if_changed();
            }
            if let Some(m) = self.mixer.as_mut() {
                if let Some(level) = m.get() {
                    self.last_level = level.clamp(0.0, 1.0);
                }
            }
        }
        self.last_level
    }

    pub fn read_gain(&mut self) -> f32 {
        volume_level_to_gain(self.read_level())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_and_mutes_pcm_and_maps_perceptual_volume_gain() {
        let mut pcm = Vec::new();
        pcm.extend_from_slice(&10_000i16.to_le_bytes());
        pcm.extend_from_slice(&(-10_000i16).to_le_bytes());
        scale_pcm_s16le(&mut pcm, 0.5);
        assert_eq!(i16::from_le_bytes([pcm[0], pcm[1]]), 5000);
        assert_eq!(i16::from_le_bytes([pcm[2], pcm[3]]), -5000);

        scale_pcm_s16le(&mut pcm, 0.0);
        assert_eq!(pcm, vec![0, 0, 0, 0]);

        assert_eq!(volume_level_to_gain(0.0), 0.0);
        assert!((volume_level_to_gain(0.5) - 0.125).abs() < 1e-6);
        assert!((volume_level_to_gain(1.0) - 1.0).abs() < 1e-6);

        assert_eq!(level_to_airplay_db(0.0), -144.0);
        assert!((level_to_airplay_db(0.5) - (-15.0)).abs() < 1e-4);
        assert!((level_to_airplay_db(1.0) - 0.0).abs() < 1e-4);
    }

    #[test]
    fn tuning_file_stamp_tracks_create_update_and_delete() {
        let dir = std::env::temp_dir().join(format!("gizlet-cast-tuning-stamp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("audio-tuning.json");
        assert_eq!(read_tuning_file_stamp(&path), None);

        std::fs::write(&path, "{\"version\":1}").unwrap();
        let s1 = read_tuning_file_stamp(&path).expect("created stamp");
        std::fs::write(&path, "{\"version\":1,\"speaker_headroom_db\":10}").unwrap();
        let s2 = read_tuning_file_stamp(&path).expect("updated stamp");
        assert_ne!(s1, s2);

        std::fs::remove_file(&path).unwrap();
        assert_eq!(read_tuning_file_stamp(&path), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
