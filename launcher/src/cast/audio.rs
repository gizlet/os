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

use crate::cast::CastAudioMode;
use std::sync::atomic::AtomicBool;

/// Returns whether the system-wide PipeWire daemon is ready for Cast audio capture.
pub fn audio_supported() -> bool {
    crate::pipewire::socket_ready()
}

/// Active PipeWire audio capture session for `gizlet-castd`.
pub struct CastAudioCapture {
    mode: CastAudioMode,
    #[cfg(target_os = "linux")]
    _null_sink: Option<crate::pipewire::linux::PwNullSink>,
    #[cfg(target_os = "linux")]
    stream: crate::pipewire::linux::PwCaptureStream,
}

impl CastAudioCapture {
    pub fn open(mode: CastAudioMode) -> Result<Self, String> {
        #[cfg(target_os = "linux")]
        {
            let (null_sink, target) = match mode {
                CastAudioMode::TvOnly => {
                    let sink = crate::pipewire::linux::PwNullSink::create(
                        crate::pipewire::CAST_NULL_SINK_NAME,
                        "Gizlet Cast Audio",
                        4000,
                    )?;
                    (Some(sink), Some(crate::pipewire::CAST_NULL_SINK_NAME))
                }
                CastAudioMode::Both => (None, None),
            };
            let stream = crate::pipewire::linux::PwCaptureStream::open(target)?;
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
    crate::pipewire::slider_to_pw_linear(level)
}

/// Tracks the live system volume so hardware volume keys and `Settings → Sound`
/// attenuate and mute cast audio sent to the TV without spawning `amixer`.
pub struct SystemVolumeTracker {
    #[cfg(target_os = "linux")]
    mixer: Option<crate::audio_volume::AudioVolume>,
    last_gain: f32,
}

impl Default for SystemVolumeTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemVolumeTracker {
    pub fn new() -> Self {
        #[cfg(target_os = "linux")]
        let mixer = crate::audio_volume::AudioVolume::detect().ok();
        Self {
            #[cfg(target_os = "linux")]
            mixer,
            last_gain: 1.0,
        }
    }

    pub fn read_gain(&mut self) -> f32 {
        #[cfg(target_os = "linux")]
        {
            use crate::audio_volume::VolumeLevel;
            if self.mixer.is_none() {
                self.mixer = crate::audio_volume::AudioVolume::detect().ok();
            }
            if let Some(m) = self.mixer.as_mut() {
                if let Some(level) = m.get() {
                    self.last_gain = volume_level_to_gain(level);
                }
            }
        }
        self.last_gain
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
    }
}
