//! Device-wide onboard speaker audio tuning persisted under
//! `<prefix>/device/settings/audio-tuning.json`.
//!
//! Covers board-adaptive, speaker-only tuning knobs applied immediately without
//! rebooting and shared between `gizlet-launcher`, `gizlet-system-ui`,
//! `gizlet-castd`, and `gizlet host`:
//! - **Digital speaker boost ceiling** (`0..=+12 dB` in 2 dB steps, default
//!   `+8 dB`, capped automatically to the installed rootfs
//!   `libgizlet_boost_ladspa.so` `gain_db` upper bound so older v0.24.x cards
//!   keep working cleanly over OTA).
//! - **Analog `Line Out` stage level** on Allwinner codecs (H700 / A133,
//!   typically `16..=31`, default `31 = 0.0 dB`), allowing per-unit distortion
//!   trimming (e.g. `28/31 = -4.5 dB`) and lifting reset-default `17/31` cards.
//! - **Hardware speaker headroom** on single-stage codecs without `Line Out`
//!   (RK817 across RK3326 / RK3566, `10 / 6 / 4 / 2 / 0 dB` below `0 dBFS`,
//!   default `2 dB` on direct Class-D `SPK` speakers and `0 dB` on external-amp
//!   boards).
//!
//! Headphones, Bluetooth A2DP, USB Audio, and AirPlay Cast automatically bypass
//! speaker boost and headroom; on boards with `Line Out`, headphones restore
//! `Line Out` to its maximum (`0 dB`) so shared-output jacks (such as H700) are
//! never attenuated by speaker distortion trim.

use serde::{Deserialize, Deserializer, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Current JSON schema version written to `audio-tuning.json`.
pub const STORE_VERSION: u32 = 1;

/// Discrete speaker digital boost ceilings (dB), ascending.
pub const BOOST_STEPS_DB: &[u8] = &[0, 2, 4, 6, 8, 10, 12];

/// Default speaker digital boost ceiling (dB); steps above this are marked warn.
pub const DEFAULT_BOOST_DB: u8 = 8;

/// Maximum recommended boost ceiling (dB) before highlighting as high-gain.
pub const STOCK_MAX_BOOST_DB: u8 = 8;

/// Discrete hardware speaker headroom values (dB below `0 dBFS`), ordered from
/// quietest (`-10 dB`) to loudest (`0 dB`) for left-to-right display.
pub const HEADROOM_STEPS_DB: &[u8] = &[10, 6, 4, 2, 0];

/// Default speaker headroom (dB) for direct RK817 Class-D `SPK` speakers.
pub const DEFAULT_DIRECT_SPK_HEADROOM_DB: u8 = 2;

/// Default speaker headroom (dB) for external-amp or DAC-controlled boards.
pub const DEFAULT_CLEAN_HEADROOM_DB: u8 = 0;

/// Lowest `Line Out` raw step offered in Settings (`-22.5 dB` at 1.5 dB/step on
/// Allwinner codecs) so users cannot accidentally hide the speaker output.
pub const LINE_OUT_MIN_SAFE: u8 = 16;

/// Returns `<prefix>/device/settings/audio-tuning.json`.
pub fn audio_tuning_path(prefix: &Path) -> PathBuf {
    prefix.join("device/settings/audio-tuning.json")
}

fn default_version() -> u32 {
    STORE_VERSION
}

fn deserialize_opt_u8<'de, D>(deserializer: D) -> Result<Option<u8>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Option::<serde_json::Value>::deserialize(deserializer)?;
    let Some(val) = raw else {
        return Ok(None);
    };
    if let Some(u) = val.as_u64() {
        return Ok(Some(u.min(u64::from(u8::MAX)) as u8));
    }
    if let Some(i) = val.as_i64() {
        return Ok(Some(i.clamp(0, i64::from(u8::MAX)) as u8));
    }
    if let Some(f) = val.as_f64() {
        if f.is_finite() {
            return Ok(Some(f.round().clamp(0.0, f64::from(u8::MAX)) as u8));
        }
    }
    Ok(None)
}

/// Persisted speaker tuning overrides. `None` means "use the board's default".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioTuning {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default, deserialize_with = "deserialize_opt_u8")]
    pub speaker_boost_max_db: Option<u8>,
    #[serde(default, deserialize_with = "deserialize_opt_u8")]
    pub speaker_headroom_db: Option<u8>,
    #[serde(default, deserialize_with = "deserialize_opt_u8")]
    pub line_out_level: Option<u8>,
}

impl Default for AudioTuning {
    fn default() -> Self {
        Self {
            version: STORE_VERSION,
            speaker_boost_max_db: None,
            speaker_headroom_db: None,
            line_out_level: None,
        }
    }
}

impl AudioTuning {
    /// Returns true when no override is configured (all fields default).
    pub fn is_empty(self) -> bool {
        self.speaker_boost_max_db.is_none()
            && self.speaker_headroom_db.is_none()
            && self.line_out_level.is_none()
    }

    /// Loads `audio-tuning.json` from `prefix`, falling back to defaults if
    /// missing or malformed.
    pub fn load(prefix: &Path) -> Self {
        let Ok(bytes) = fs::read(audio_tuning_path(prefix)) else {
            return Self::default();
        };
        Self::parse(&bytes)
    }

    /// Parses JSON bytes into [`AudioTuning`], returning defaults on any error.
    pub fn parse(bytes: &[u8]) -> Self {
        let Ok(mut parsed) = serde_json::from_slice::<AudioTuning>(bytes) else {
            return Self::default();
        };
        parsed.version = STORE_VERSION;
        parsed
    }

    /// Returns the effective speaker boost ceiling (dB) capped to `max_boost_db`.
    pub fn effective_boost_db(self, max_boost_db: f32) -> f32 {
        let cap = if max_boost_db.is_finite() {
            max_boost_db.clamp(0.0, f32::from(*BOOST_STEPS_DB.last().unwrap_or(&12)))
        } else {
            f32::from(DEFAULT_BOOST_DB)
        };
        let wanted = self
            .speaker_boost_max_db
            .map_or(f32::from(DEFAULT_BOOST_DB), f32::from);
        wanted.clamp(0.0, cap)
    }

    /// Encodes `self` into the single-line IPC format carried by `ControlLine::AudioTuning`.
    pub fn to_control_args(self) -> String {
        let fmt = |v: Option<u8>| v.map_or_else(|| "-".to_string(), |n| n.to_string());
        format!(
            "{} {} {}",
            fmt(self.speaker_boost_max_db),
            fmt(self.speaker_headroom_db),
            fmt(self.line_out_level),
        )
    }

    /// Decodes a `ControlLine::AudioTuning` payload.
    pub fn parse_control_args(text: &str) -> Option<Self> {
        let mut parts = text.split_whitespace();
        let parse_opt = |tok: &str| -> Option<Option<u8>> {
            if tok == "-" {
                Some(None)
            } else {
                tok.parse::<u8>().ok().map(Some)
            }
        };
        let boost = parse_opt(parts.next()?)?;
        let headroom = parse_opt(parts.next()?)?;
        let line_out = parse_opt(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            version: STORE_VERSION,
            speaker_boost_max_db: boost,
            speaker_headroom_db: headroom,
            line_out_level: line_out,
        })
    }
}

/// Hardware capabilities for a discrete `Line Out` analog playback stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineOutCaps {
    /// Minimum selectable step shown in Settings (clamped above mute).
    pub min: u8,
    /// Maximum hardware step (also the default `0 dB` setting).
    pub max: u8,
    /// Raw ALSA control minimum/maximum.
    pub hw_min: i64,
    pub hw_max: i64,
    /// Step size in 0.01 dB (e.g. `150` for `1.5 dB/step`), or `0` if unknown.
    pub step_centi_db: i32,
    /// Gain at `max` in 0.01 dB (typically `0` for `0.0 dB`), valid when `step_centi_db > 0`.
    pub max_centi_db: i32,
    /// Default raw step applied when `line_out_level` is `None`.
    pub default_level: u8,
}

impl LineOutCaps {
    /// Builds safe `LineOutCaps` from raw ALSA bounds and an optional `(min_db, max_db)` range.
    pub fn from_hw(hw_min: i64, hw_max: i64, db_bounds: Option<(f32, f32)>) -> Option<Self> {
        if hw_max <= hw_min {
            return None;
        }
        let max = hw_max.clamp(1, i64::from(u8::MAX)) as u8;
        let min_hw_u8 = hw_min.clamp(0, i64::from(u8::MAX)) as u8;
        let min = if max > LINE_OUT_MIN_SAFE {
            LINE_OUT_MIN_SAFE.max(min_hw_u8)
        } else {
            min_hw_u8
        };
        if max <= min {
            return None;
        }
        let (step_centi_db, max_centi_db) = match db_bounds {
            Some((db_min, db_max)) if db_min.is_finite() && db_max.is_finite() && db_max > db_min => {
                let step = ((db_max - db_min) * 100.0 / (hw_max - hw_min) as f32).round() as i32;
                let top = (db_max * 100.0).round() as i32;
                (step.max(1), top)
            }
            _ => (0, 0),
        };
        Some(Self {
            min,
            max,
            hw_min,
            hw_max,
            step_centi_db,
            max_centi_db,
            default_level: max,
        })
    }

    /// Returns the estimated gain (dB) for `level` when the codec reports a dB scale.
    pub fn level_db(&self, level: u8) -> Option<f32> {
        if self.step_centi_db <= 0 {
            return None;
        }
        let steps_below = i32::from(self.max) - i32::from(level.clamp(self.min, self.max));
        let centi = self.max_centi_db - steps_below * self.step_centi_db;
        Some(centi as f32 / 100.0)
    }

    /// Formats a `Line Out` level as `"28/31 (-4.5 dB)"` (or `"28/31"` without dB info).
    pub fn format_level(&self, level: u8) -> String {
        let lv = level.clamp(self.min, self.max);
        match self.level_db(lv) {
            Some(db) => {
                let shown = if db.abs() < 0.05 { 0.0 } else { db };
                format!("{lv}/{} ({shown:.1} dB)", self.max)
            }
            None => format!("{lv}/{}", self.max),
        }
    }

    /// Normalized position of `level` in `0.0..=1.0` across `min..=max`.
    pub fn fraction(&self, level: u8) -> f32 {
        let span = f32::from(self.max.saturating_sub(self.min));
        if span <= 0.0 {
            return 1.0;
        }
        (f32::from(level.clamp(self.min, self.max).saturating_sub(self.min)) / span).clamp(0.0, 1.0)
    }

    /// Tick labels across `min..=max` (up to 6 evenly spaced integer ticks).
    pub fn tick_labels(&self) -> Vec<String> {
        let span = usize::from(self.max.saturating_sub(self.min));
        if span == 0 {
            return vec![self.max.to_string()];
        }
        let segments = span.min(5);
        let mut out = Vec::with_capacity(segments + 1);
        for i in 0..=segments {
            let lv = self.min as usize + (span * i + segments / 2) / segments;
            out.push(lv.to_string());
        }
        out
    }
}

/// Detected onboard audio tuning capabilities for the active board & rootfs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioTuningCaps {
    /// True when the PipeWire `gizlet_onboard_sink` LADSPA boost plugin is present.
    pub has_boost: bool,
    /// Highest selectable boost step (dB) backed by the installed rootfs plugin (`8` or `12`).
    pub max_boost_db: u8,
    /// Board default boost ceiling (dB).
    pub default_boost_db: u8,
    /// True when hardware speaker headroom is tunable (single-stage codecs without `Line Out`).
    pub has_headroom: bool,
    /// Board default headroom (dB below `0 dBFS`).
    pub default_headroom_db: u8,
    /// True when driving a direct RK817 Class-D `SPK` output where `0 dB` headroom warns.
    pub is_direct_speaker: bool,
    /// Discrete `Line Out` analog stage capabilities (Allwinner H700 / A133).
    pub line_out: Option<LineOutCaps>,
}

impl AudioTuningCaps {
    /// Quantizes a probed LADSPA upper bound (dB) to the highest supported UI step.
    pub fn max_boost_step_for(probed_db: f32) -> u8 {
        let cap = if probed_db.is_finite() { probed_db } else { f32::from(DEFAULT_BOOST_DB) };
        BOOST_STEPS_DB
            .iter()
            .copied()
            .rev()
            .find(|&s| f32::from(s) <= cap + 0.05)
            .unwrap_or(0)
    }

    /// Returns the slice of selectable boost steps (dB) up to `max_boost_db`.
    pub fn boost_steps(&self) -> &'static [u8] {
        let count = BOOST_STEPS_DB
            .iter()
            .take_while(|&&s| s <= self.max_boost_db)
            .count();
        &BOOST_STEPS_DB[..count.max(1)]
    }

    /// Returns true when at least one speaker tuning control is supported.
    pub fn has_any(&self) -> bool {
        self.has_boost || self.has_headroom || self.line_out.is_some()
    }
}

/// Combined hardware capabilities and active persisted tuning shown in Settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioTuningState {
    pub caps: AudioTuningCaps,
    pub tuning: AudioTuning,
}

impl AudioTuningState {
    pub fn new(caps: AudioTuningCaps, raw: AudioTuning) -> Self {
        let tuning = normalize_for_caps(raw, &caps);
        Self { caps, tuning }
    }

    pub fn effective_boost_db(&self) -> u8 {
        self.tuning
            .speaker_boost_max_db
            .unwrap_or(self.caps.default_boost_db)
            .min(self.caps.max_boost_db)
    }

    pub fn effective_headroom_db(&self) -> u8 {
        self.tuning
            .speaker_headroom_db
            .unwrap_or(self.caps.default_headroom_db)
    }

    pub fn effective_line_out(&self) -> Option<u8> {
        let lo = self.caps.line_out.as_ref()?;
        Some(
            self.tuning
                .line_out_level
                .unwrap_or(lo.default_level)
                .clamp(lo.min, lo.max),
        )
    }

    pub fn is_default(&self) -> bool {
        self.tuning.is_empty()
    }

    pub fn boost_is_warn(&self) -> bool {
        self.caps.has_boost && self.effective_boost_db() > STOCK_MAX_BOOST_DB
    }

    pub fn headroom_is_warn(&self) -> bool {
        self.caps.has_headroom && self.caps.is_direct_speaker && self.effective_headroom_db() == 0
    }

    pub fn any_warn(&self) -> bool {
        self.boost_is_warn() || self.headroom_is_warn()
    }

    pub fn normalized(&self, raw: AudioTuning) -> AudioTuning {
        normalize_for_caps(raw, &self.caps)
    }

    pub fn step_boost(&self, delta: i32, wrap: bool) -> Option<AudioTuning> {
        if !self.caps.has_boost {
            return None;
        }
        let steps = self.caps.boost_steps();
        if steps.len() < 2 {
            return None;
        }
        let cur = self.effective_boost_db();
        let idx = steps.iter().position(|&v| v == cur).unwrap_or(0) as i32;
        let next_idx = if wrap {
            (idx + delta).rem_euclid(steps.len() as i32) as usize
        } else {
            (idx + delta).clamp(0, steps.len() as i32 - 1) as usize
        };
        if next_idx as i32 == idx {
            return None;
        }
        let mut next = self.tuning;
        let val = steps[next_idx];
        next.speaker_boost_max_db = (val != self.caps.default_boost_db).then_some(val);
        Some(self.normalized(next))
    }

    pub fn step_headroom(&self, delta: i32, wrap: bool) -> Option<AudioTuning> {
        if !self.caps.has_headroom {
            return None;
        }
        let cur = self.effective_headroom_db();
        let idx = HEADROOM_STEPS_DB.iter().position(|&v| v == cur).unwrap_or(0) as i32;
        let len = HEADROOM_STEPS_DB.len() as i32;
        let next_idx = if wrap {
            (idx + delta).rem_euclid(len) as usize
        } else {
            (idx + delta).clamp(0, len - 1) as usize
        };
        if next_idx as i32 == idx {
            return None;
        }
        let mut next = self.tuning;
        let val = HEADROOM_STEPS_DB[next_idx];
        next.speaker_headroom_db = (val != self.caps.default_headroom_db).then_some(val);
        Some(self.normalized(next))
    }

    pub fn step_line_out(&self, delta: i32, wrap: bool) -> Option<AudioTuning> {
        let lo = self.caps.line_out.as_ref()?;
        let cur = i32::from(self.effective_line_out()?);
        let min = i32::from(lo.min);
        let max = i32::from(lo.max);
        let span = max - min + 1;
        if span <= 1 {
            return None;
        }
        let next_val = if wrap {
            min + (cur - min + delta).rem_euclid(span)
        } else {
            (cur + delta).clamp(min, max)
        } as u8;
        if i32::from(next_val) == cur {
            return None;
        }
        let mut next = self.tuning;
        next.line_out_level = (next_val != lo.default_level).then_some(next_val);
        Some(self.normalized(next))
    }
}

/// Snaps `db` to the nearest allowed step in `BOOST_STEPS_DB` up to `max_boost_db`.
pub fn snap_boost_db(db: f32, max_boost_db: u8) -> u8 {
    let clamped = if db.is_finite() {
        db.clamp(0.0, f32::from(max_boost_db))
    } else {
        0.0
    };
    BOOST_STEPS_DB
        .iter()
        .copied()
        .filter(|&s| s <= max_boost_db)
        .min_by(|&a, &b| {
            let da = (f32::from(a) - clamped).abs();
            let db_ = (f32::from(b) - clamped).abs();
            da.total_cmp(&db_)
        })
        .unwrap_or(0)
}

/// Snaps `headroom_db` (positive attenuation below 0 dBFS) to the nearest step in `HEADROOM_STEPS_DB`.
pub fn snap_headroom_db(headroom_db: f32) -> u8 {
    let clamped = if headroom_db.is_finite() {
        headroom_db.clamp(0.0, 10.0)
    } else {
        0.0
    };
    HEADROOM_STEPS_DB
        .iter()
        .copied()
        .min_by(|&a, &b| {
            let da = (f32::from(a) - clamped).abs();
            let db_ = (f32::from(b) - clamped).abs();
            da.total_cmp(&db_)
        })
        .unwrap_or(DEFAULT_DIRECT_SPK_HEADROOM_DB)
}

/// Normalizes `raw` against `caps`, snapping values to supported steps and
/// clearing fields that equal the board default or do not apply to the board.
pub fn normalize_for_caps(raw: AudioTuning, caps: &AudioTuningCaps) -> AudioTuning {
    let speaker_boost_max_db = if caps.has_boost {
        raw.speaker_boost_max_db.and_then(|v| {
            let snapped = snap_boost_db(f32::from(v), caps.max_boost_db);
            (snapped != caps.default_boost_db).then_some(snapped)
        })
    } else {
        None
    };
    let speaker_headroom_db = if caps.has_headroom {
        raw.speaker_headroom_db.and_then(|v| {
            let snapped = snap_headroom_db(f32::from(v));
            (snapped != caps.default_headroom_db).then_some(snapped)
        })
    } else {
        None
    };
    let line_out_level = caps.line_out.as_ref().and_then(|lo| {
        raw.line_out_level.and_then(|v| {
            let clamped = v.clamp(lo.min, lo.max);
            (clamped != lo.default_level).then_some(clamped)
        })
    });
    AudioTuning {
        version: STORE_VERSION,
        speaker_boost_max_db,
        speaker_headroom_db,
        line_out_level,
    }
}

/// Saves `tuning` normalized against `caps` under `prefix`. Removes the file
/// when all values match the board's defaults.
pub fn save(prefix: &Path, tuning: AudioTuning, caps: &AudioTuningCaps) -> io::Result<AudioTuning> {
    let normalized = normalize_for_caps(tuning, caps);
    if normalized.is_empty() {
        remove(prefix)?;
        return Ok(normalized);
    }
    let path = audio_tuning_path(prefix);
    let mut bytes = serde_json::to_vec_pretty(&normalized).map_err(io::Error::other)?;
    bytes.push(b'\n');
    crate::write_atomic(&path, &bytes)?;
    Ok(normalized)
}

/// Deletes `audio-tuning.json` if present and fsyncs its parent directory.
pub fn remove(prefix: &Path) -> io::Result<()> {
    let path = audio_tuning_path(prefix);
    match fs::remove_file(&path) {
        Ok(()) => crate::sync_parent_dir(&path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Infers [`AudioTuningCaps`] from a parsed onboard ALSA mixer snapshot and
/// PipeWire boost plugin availability/ceiling.
pub fn caps_from_mixer(
    mixer: &crate::diagnostics::audio::MixerState,
    has_boost: bool,
    probed_boost_max_db: f32,
    line_out_db_bounds: Option<(f32, f32)>,
) -> AudioTuningCaps {
    let line_out = mixer.line_out.as_ref().and_then(|v| {
        let bounds = line_out_db_bounds.or_else(|| {
            // Fall back to known Allwinner 1.5 dB/step scale only when the
            // control matches `0..=31` and reports a dB reading.
            let db = v.db?;
            if v.min == 0 && v.max == 31 && v.value <= 31 {
                let top = db + (31 - v.value) as f32 * 1.5;
                if top.abs() <= 1.0 {
                    return Some((top - 31.0 * 1.5, top));
                }
            }
            None
        });
        LineOutCaps::from_hw(v.min, v.max, bounds)
    });
    let has_internal_speakers = mixer.internal_speakers.is_some();
    let has_playback_mux = mixer.playback_mux.is_some();
    let is_direct_speaker = has_playback_mux && !has_internal_speakers && line_out.is_none();
    let has_headroom = line_out.is_none()
        && mixer
            .master
            .as_ref()
            .and_then(|m| m.db)
            .is_some();
    let default_headroom_db = if is_direct_speaker {
        DEFAULT_DIRECT_SPK_HEADROOM_DB
    } else {
        DEFAULT_CLEAN_HEADROOM_DB
    };
    let max_boost_db = if has_boost {
        AudioTuningCaps::max_boost_step_for(probed_boost_max_db)
    } else {
        0
    };
    let default_boost_db = DEFAULT_BOOST_DB.min(max_boost_db);
    AudioTuningCaps {
        has_boost,
        max_boost_db,
        default_boost_db,
        has_headroom,
        default_headroom_db,
        is_direct_speaker,
        line_out,
    }
}

/// Probes onboard ALSA mixer + PipeWire boost plugin and loads persisted tuning.
#[cfg(target_os = "linux")]
pub fn detect_on_device(prefix: &Path) -> Option<AudioTuningState> {
    use crate::diagnostics::audio::{read_mixer, run_amixer};

    let card = crate::usb_audio::onboard_card();
    let mixer = read_mixer(card).unwrap_or_default();
    let line_out_db_bounds = mixer.line_out.as_ref().and_then(|_| {
        run_amixer(card, &["cget", "name='Line Out Playback Volume'"])
            .ok()
            .and_then(|out| crate::audio_volume::db_range(&out))
    });
    let has_boost = crate::pipewire::query_graph()
        .ok()
        .is_some_and(|g| g.onboard_boost_sink().is_some())
        || Path::new(crate::pipewire::BOOST_LADSPA_PLUGIN).is_file()
            && crate::pipewire::socket_ready();
    let probed_max = crate::pipewire::probe_boost_max_db();
    let caps = caps_from_mixer(&mixer, has_boost, probed_max, line_out_db_bounds);
    if !caps.has_any() {
        return None;
    }
    let raw = AudioTuning::load(prefix);
    Some(AudioTuningState::new(caps, raw))
}

/// Applies the board's `Line Out` raw level (if present) for the active output:
/// `tuning.line_out_level` (or `max` default) on speakers, and `max` (`0 dB`)
/// whenever headphones are inserted so shared jacks (H700) stay unattenuated.
///
/// Returns `Ok(true)` when a `Line Out` control was found (and matched or
/// updated), `Ok(false)` when the card has no `Line Out` control.
#[cfg(target_os = "linux")]
pub fn apply_onboard_line_out(card: u32, tuning: AudioTuning, headphones: bool) -> Result<bool, String> {
    use crate::diagnostics::audio::{parse_amixer_scontents, run_amixer, set_mixer_volume};

    let Ok(raw) = run_amixer(card, &["sget", "Line Out"]) else {
        return Ok(false);
    };
    let parsed = parse_amixer_scontents(&raw);
    let Some(vol) = parsed.line_out else {
        return Ok(false);
    };
    let Some(caps) = LineOutCaps::from_hw(vol.min, vol.max, None) else {
        return Ok(false);
    };
    let target = if headphones {
        caps.max
    } else {
        tuning
            .line_out_level
            .map_or(caps.default_level, |v| v.clamp(caps.min, caps.max))
    };
    if vol.value != i64::from(target) {
        set_mixer_volume(card, "Line Out", i64::from(target)).map_err(|e| e.to_string())?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::audio::parse_amixer_scontents;

    fn temp_prefix(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gizlet-audio-tuning-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn roundtrips_json_and_removes_file_when_default() {
        let prefix = temp_prefix("roundtrip");
        let caps = AudioTuningCaps {
            has_boost: true,
            max_boost_db: 12,
            default_boost_db: 8,
            has_headroom: false,
            default_headroom_db: 0,
            is_direct_speaker: false,
            line_out: LineOutCaps::from_hw(0, 31, Some((-46.5, 0.0))),
        };
        let path = audio_tuning_path(&prefix);
        assert_eq!(AudioTuning::load(&prefix), AudioTuning::default());

        let saved = save(
            &prefix,
            AudioTuning {
                version: 1,
                speaker_boost_max_db: Some(11), // snaps to 10 or 12
                speaker_headroom_db: Some(4),   // ignored when has_headroom == false
                line_out_level: Some(28),
            },
            &caps,
        )
        .unwrap();
        assert!(path.is_file());
        assert_eq!(saved.line_out_level, Some(28));
        assert_eq!(saved.speaker_headroom_db, None);
        assert!(matches!(saved.speaker_boost_max_db, Some(10 | 12)));
        assert_eq!(AudioTuning::load(&prefix), saved);

        // Saving defaults removes the file cleanly.
        let cleared = save(
            &prefix,
            AudioTuning {
                version: 1,
                speaker_boost_max_db: Some(8),
                speaker_headroom_db: None,
                line_out_level: Some(31),
            },
            &caps,
        )
        .unwrap();
        assert!(cleared.is_empty());
        assert!(!path.exists());

        let _ = fs::remove_dir_all(&prefix);
    }

    #[test]
    fn parses_float_and_corrupt_json_safely() {
        let parsed = AudioTuning::parse(
            br#"{"version":1,"speaker_boost_max_db":12.0,"speaker_headroom_db":2,"line_out_level":28}"#,
        );
        assert_eq!(parsed.speaker_boost_max_db, Some(12));
        assert_eq!(parsed.speaker_headroom_db, Some(2));
        assert_eq!(parsed.line_out_level, Some(28));

        let corrupt = AudioTuning::parse(b"{not valid json");
        assert_eq!(corrupt, AudioTuning::default());
    }

    #[test]
    fn control_args_roundtrip() {
        let cfg = AudioTuning {
            version: 1,
            speaker_boost_max_db: Some(10),
            speaker_headroom_db: None,
            line_out_level: Some(28),
        };
        let wire = cfg.to_control_args();
        assert_eq!(wire, "10 - 28");
        assert_eq!(AudioTuning::parse_control_args(&wire), Some(cfg));
        assert_eq!(
            AudioTuning::parse_control_args("- - -"),
            Some(AudioTuning::default())
        );
        assert_eq!(AudioTuning::parse_control_args("10 -"), None);
        assert_eq!(AudioTuning::parse_control_args("bad - -"), None);
    }

    #[test]
    fn detects_h700_and_rk817_capabilities_and_legacy_boost_cap() {
        let h700_raw = "\
Simple mixer control 'Line Out',0
  Capabilities: pvolume pvolume-joined pswitch pswitch-joined
  Limits: Playback 0 - 31
  Mono: Playback 17 [55%] [-21.00dB] [on]
Simple mixer control 'DAC',0
  Capabilities: pvolume
  Limits: Playback 0 - 63
  Front Left: Playback 63 [100%] [0.00dB]
";
        let h700 = caps_from_mixer(&parse_amixer_scontents(h700_raw), true, 8.0, Some((-46.5, 0.0)));
        assert_eq!(h700.boost_steps(), &[0, 2, 4, 6, 8]);
        assert!(!h700.has_headroom);
        let lo = h700.line_out.as_ref().unwrap();
        assert_eq!((lo.min, lo.max, lo.default_level), (16, 31, 31));
        assert_eq!(lo.format_level(28), "28/31 (-4.5 dB)");
        assert_eq!(lo.tick_labels(), vec!["16", "19", "22", "25", "28", "31"]);

        let v30_raw = "\
Simple mixer control 'Master',0
  Capabilities: pvolume
  Limits: Playback 0 - 255
  Front Left: Playback 250 [98%] [-1.88dB]
Simple mixer control 'Playback Mux',0
  Capabilities: penum
  Items: 'HP' 'SPK'
  Item0: 'SPK'
";
        let v30 = caps_from_mixer(&parse_amixer_scontents(v30_raw), true, 12.0, None);
        assert_eq!(v30.boost_steps(), &[0, 2, 4, 6, 8, 10, 12]);
        assert!(v30.has_headroom);
        assert!(v30.is_direct_speaker);
        assert_eq!(v30.default_headroom_db, 2);
        assert!(v30.line_out.is_none());

        let state = AudioTuningState::new(v30, AudioTuning::default());
        assert!(!state.any_warn());
        let oc_hr = state.step_headroom(1, false).unwrap();
        let st_hr = AudioTuningState::new(state.caps.clone(), oc_hr);
        assert_eq!(st_hr.effective_headroom_db(), 0);
        assert!(st_hr.headroom_is_warn());
    }
}
