//! Device-wide onboard speaker audio tuning persisted under
//! `<prefix>/device/settings/audio-tuning.json`, layered over per-board
//! defaults and safety limits declared in `/proc/device-tree/gizlet-audio`.
//!
//! Covers board-adaptive, speaker-only tuning knobs applied immediately without
//! rebooting and shared between `gizlet-launcher`, `gizlet-system-ui`,
//! `gizlet-castd`, and `gizlet host`:
//! - **Digital speaker boost ceiling** (`0..=+12 dB` in 2 dB steps, default
//!   `+4 dB` or board-declared `speaker-boost-default-db`, capped to both the
//!   installed rootfs `libgizlet_boost_ladspa.so` `gain_db` upper bound and
//!   any board `speaker-boost-max-db`).
//! - **Analog `Line Out` stage level** on Allwinner codecs (H700 / A133,
//!   typically `16..=31`, with per-board `line-out-default`, safe warning
//!   ceiling `line-out-stock-max`, and optional hard cap `line-out-max`).
//!   Boards without `/gizlet-audio` leave Debian's ALSA `Line Out` default
//!   untouched until the user explicitly overrides it in Settings.
//! - **Separate analog `Headphone` stage** (e.g. Allwinner A133 `HPOUT`),
//!   restored at boot to the board's `headphone-default` (`0 dB`).
//! - **Hardware speaker headroom** on single-stage codecs without `Line Out`
//!   (RK817 across RK3326 / RK3566, `10 / 6 / 4 / 2 / 0 dB` below `0 dBFS`,
//!   using board-declared `speaker-headroom-{default,stock-min,min}-db` or
//!   mixer heuristics when unconfigured).
//!
//! Headphones, Bluetooth A2DP, USB Audio, and AirPlay Cast automatically bypass
//! speaker boost and headroom; on boards with `Line Out`, headphones restore
//! `Line Out` to `line-out-headphone` (`0 dB`) so shared-output jacks (such as
//! H700) are never attenuated by speaker distortion trim.

use serde::{Deserialize, Deserializer, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::sync::OnceLock;

/// Device Tree node exposed by board DTBs declaring per-board audio defaults
/// and safe / hard limits (parallel to `/proc/device-tree/gizlet-freq`).
pub const DT_AUDIO_DIR: &str = "/proc/device-tree/gizlet-audio";

/// Boot-scoped baseline `Line Out` level captured on unconfigured boards
/// (no `/proc/device-tree/gizlet-audio`) before the first user override
/// changes the ALSA control, so clearing the override / Restore Default Audio
/// restores Debian's pre-override hardware level.
pub const LINE_OUT_BASELINE_PATH: &str = "/run/gizlet/audio-line-out-baseline";

/// Current JSON schema version written to `audio-tuning.json`.
pub const STORE_VERSION: u32 = 1;

/// Discrete speaker digital boost ceilings (dB), ascending.
pub const BOOST_STEPS_DB: &[u8] = &[0, 2, 4, 6, 8, 10, 12];

/// Default speaker digital boost ceiling (dB).
pub const DEFAULT_BOOST_DB: u8 = 4;

/// Maximum recommended boost ceiling (dB) before highlighting as high-gain.
pub const STOCK_MAX_BOOST_DB: u8 = 6;

/// Discrete hardware speaker headroom values (dB below `0 dBFS`), ordered from
/// quietest (`-10 dB`) to loudest (`0 dB`) for left-to-right display.
pub const HEADROOM_STEPS_DB: &[u8] = &[10, 6, 4, 2, 0];

/// Default speaker headroom (dB) for direct RK817 Class-D `SPK` speakers.
pub const DEFAULT_DIRECT_SPK_HEADROOM_DB: u8 = 4;

/// Default speaker headroom (dB) for external-amp or DAC-controlled boards.
pub const DEFAULT_CLEAN_HEADROOM_DB: u8 = 0;

/// Lowest `Line Out` raw step offered in Settings (`-22.5 dB` at 1.5 dB/step on
/// Allwinner codecs) so users cannot accidentally hide the speaker output.
pub const LINE_OUT_MIN_SAFE: u8 = 16;

/// Board-declared audio defaults and limits read from
/// `/proc/device-tree/gizlet-audio`.
///
/// Every property is optional: boards only declare the stages they own, and
/// boards without `/gizlet-audio` keep Debian's ALSA defaults and fallback
/// mixer heuristics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BoardAudioConfig {
    /// Default digital speaker boost ceiling (dB).
    pub speaker_boost_default_db: Option<u8>,
    /// Recommended safe digital boost ceiling (dB); steps above this warn.
    pub speaker_boost_stock_max_db: Option<u8>,
    /// Hard board upper limit for digital speaker boost (dB).
    pub speaker_boost_max_db: Option<u8>,
    /// Default hardware speaker headroom (dB below `0 dBFS`, single-stage codecs).
    pub speaker_headroom_default_db: Option<u8>,
    /// Recommended safe minimum speaker headroom (dB below `0 dBFS`); lower values warn.
    pub speaker_headroom_stock_min_db: Option<u8>,
    /// Hard board floor for speaker headroom (dB below `0 dBFS`).
    pub speaker_headroom_min_db: Option<u8>,
    /// Minimum selectable `Line Out` raw step shown in Settings.
    pub line_out_min: Option<u8>,
    /// Board default `Line Out` raw step for onboard speakers.
    pub line_out_default: Option<u8>,
    /// Recommended safe maximum `Line Out` raw step for speakers; higher steps warn.
    pub line_out_stock_max: Option<u8>,
    /// Hard board upper limit for speaker `Line Out` raw step.
    pub line_out_max: Option<u8>,
    /// `Line Out` raw step applied when headphones are inserted on shared-jack boards.
    pub line_out_headphone: Option<u8>,
    /// Default raw step for a separate `Headphone` analog stage (e.g. Allwinner A133 `HPOUT`).
    pub headphone_default: Option<u8>,
}

fn read_dt_u8(dir: &Path, prop: &str) -> Option<u8> {
    let bytes = fs::read(dir.join(prop)).ok()?;
    let arr: [u8; 4] = bytes.try_into().ok()?;
    u8::try_from(u32::from_be_bytes(arr)).ok()
}

/// Reads board-declared audio defaults and limits from a
/// `/proc/device-tree/gizlet-audio`-shaped directory.
///
/// Returns `None` when `dt_dir` does not exist (unconfigured board).
pub fn read_dt_audio(dt_dir: &Path) -> Option<BoardAudioConfig> {
    if !dt_dir.is_dir() {
        return None;
    }
    Some(BoardAudioConfig {
        speaker_boost_default_db: read_dt_u8(dt_dir, "speaker-boost-default-db"),
        speaker_boost_stock_max_db: read_dt_u8(dt_dir, "speaker-boost-stock-max-db"),
        speaker_boost_max_db: read_dt_u8(dt_dir, "speaker-boost-max-db"),
        speaker_headroom_default_db: read_dt_u8(dt_dir, "speaker-headroom-default-db"),
        speaker_headroom_stock_min_db: read_dt_u8(dt_dir, "speaker-headroom-stock-min-db"),
        speaker_headroom_min_db: read_dt_u8(dt_dir, "speaker-headroom-min-db"),
        line_out_min: read_dt_u8(dt_dir, "line-out-min"),
        line_out_default: read_dt_u8(dt_dir, "line-out-default"),
        line_out_stock_max: read_dt_u8(dt_dir, "line-out-stock-max"),
        line_out_max: read_dt_u8(dt_dir, "line-out-max"),
        line_out_headphone: read_dt_u8(dt_dir, "line-out-headphone"),
        headphone_default: read_dt_u8(dt_dir, "headphone-default"),
    })
}

impl BoardAudioConfig {
    /// Returns true when the board's `/gizlet-audio` node explicitly declares
    /// any `line-out-*` property, indicating that `Line Out` is wired as an
    /// active analog output stage (e.g. Allwinner H700, unlike A133 Brick Pro
    /// whose speakers and headphones share `HPOUT`).
    pub fn declares_line_out(&self) -> bool {
        self.line_out_min.is_some()
            || self.line_out_default.is_some()
            || self.line_out_stock_max.is_some()
            || self.line_out_max.is_some()
            || self.line_out_headphone.is_some()
    }

    /// Cached per-process read of `/proc/device-tree/gizlet-audio` on Linux
    /// (`None` on non-Linux hosts or boards without `/gizlet-audio`).
    pub fn current() -> Option<Self> {
        #[cfg(target_os = "linux")]
        {
            static CACHED: OnceLock<Option<BoardAudioConfig>> = OnceLock::new();
            *CACHED.get_or_init(|| read_dt_audio(Path::new(DT_AUDIO_DIR)))
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }
}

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

    /// Returns the effective speaker boost ceiling (dB) capped to `max_boost_db`
    /// using `default_boost_db` when no user override is saved.
    pub fn effective_boost_db_with_default(self, max_boost_db: f32, default_boost_db: u8) -> f32 {
        let cap = if max_boost_db.is_finite() {
            max_boost_db.clamp(0.0, f32::from(*BOOST_STEPS_DB.last().unwrap_or(&12)))
        } else {
            f32::from(default_boost_db)
        };
        let wanted = self
            .speaker_boost_max_db
            .map_or(f32::from(default_boost_db), f32::from);
        wanted.clamp(0.0, cap)
    }

    /// Returns the effective speaker boost ceiling (dB) capped to `max_boost_db`.
    pub fn effective_boost_db(self, max_boost_db: f32) -> f32 {
        self.effective_boost_db_with_default(max_boost_db, DEFAULT_BOOST_DB)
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
    /// Maximum selectable speaker step (clamped to `hw_max` and board `line-out-max`).
    pub max: u8,
    /// Recommended safe speaker maximum; steps above this highlight as warn.
    pub stock_max: u8,
    /// Raw step applied when headphones are inserted on shared-jack boards (typically `hw_max`).
    pub headphone_level: u8,
    /// Raw ALSA control minimum/maximum.
    pub hw_min: i64,
    pub hw_max: i64,
    /// Step size in 0.01 dB (e.g. `150` for `1.5 dB/step`), or `0` if unknown.
    pub step_centi_db: i32,
    /// Gain at `hw_max` in 0.01 dB (typically `0` for `0.0 dB`), valid when `step_centi_db > 0`.
    pub max_centi_db: i32,
    /// Board-declared speaker default raw step (`None` on unconfigured boards that keep Debian's default).
    pub board_default: Option<u8>,
    /// Display/fallback default raw step (`board_default` when configured, else live ALSA value).
    pub default_level: u8,
}

impl LineOutCaps {
    /// Builds safe `LineOutCaps` from raw ALSA bounds, optional `(min_db, max_db)`
    /// range, live hardware level, and optional `/proc/device-tree/gizlet-audio`
    /// board declaration.
    pub fn from_hw_with_board(
        hw_min: i64,
        hw_max: i64,
        db_bounds: Option<(f32, f32)>,
        live_value: Option<i64>,
        board: Option<&BoardAudioConfig>,
    ) -> Option<Self> {
        if hw_max <= hw_min {
            return None;
        }
        let hw_max_u8 = hw_max.clamp(1, i64::from(u8::MAX)) as u8;
        let hw_min_u8 = hw_min.clamp(0, i64::from(u8::MAX)) as u8;
        let max = board
            .and_then(|b| b.line_out_max)
            .map_or(hw_max_u8, |m| m.clamp(hw_min_u8.saturating_add(1), hw_max_u8));
        let default_min = if max > LINE_OUT_MIN_SAFE {
            LINE_OUT_MIN_SAFE.max(hw_min_u8)
        } else {
            hw_min_u8
        };
        let min = board
            .and_then(|b| b.line_out_min)
            .map_or(default_min, |m| m.clamp(hw_min_u8, max.saturating_sub(1)));
        if max <= min {
            return None;
        }
        let headphone_level = board
            .and_then(|b| b.line_out_headphone)
            .map_or(hw_max_u8, |v| v.clamp(hw_min_u8, hw_max_u8));
        let board_default = board
            .and_then(|b| b.line_out_default)
            .map(|d| d.clamp(min, max));
        let default_level = board_default.unwrap_or_else(|| {
            live_value.map_or(max, |v| v.clamp(i64::from(min), i64::from(max)) as u8)
        });
        let stock_max = board
            .and_then(|b| b.line_out_stock_max)
            .map_or(max, |s| s.clamp(min, max));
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
            stock_max,
            headphone_level,
            hw_min,
            hw_max,
            step_centi_db,
            max_centi_db,
            board_default,
            default_level,
        })
    }

    /// Builds `LineOutCaps` from raw ALSA bounds with no board DT override.
    pub fn from_hw(hw_min: i64, hw_max: i64, db_bounds: Option<(f32, f32)>) -> Option<Self> {
        Self::from_hw_with_board(hw_min, hw_max, db_bounds, None, None)
    }

    /// Returns the estimated gain (dB) for `level` when the codec reports a dB scale.
    pub fn level_db(&self, level: u8) -> Option<f32> {
        if self.step_centi_db <= 0 {
            return None;
        }
        let clamped = i64::from(level.clamp(self.min, self.max));
        let steps_below = (self.hw_max - clamped) as i32;
        let centi = self.max_centi_db - steps_below * self.step_centi_db;
        Some(centi as f32 / 100.0)
    }

    /// Formats a `Line Out` level as `"28/31 (-4.5 dB)"` (or `"28/31"` without dB info).
    pub fn format_level(&self, level: u8) -> String {
        let lv = level.clamp(self.min, self.max);
        match self.level_db(lv) {
            Some(db) => {
                let shown = if db.abs() < 0.05 { 0.0 } else { db };
                format!("{lv}/{} ({shown:.1} dB)", self.hw_max)
            }
            None => format!("{lv}/{}", self.hw_max),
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
    /// Highest selectable boost step (dB), capped by both the rootfs plugin
    /// (`8` or `12`) and any board-declared `speaker-boost-max-db`.
    pub max_boost_db: u8,
    /// Recommended safe boost ceiling (dB); steps above this highlight as warn.
    pub stock_max_boost_db: u8,
    /// Board default boost ceiling (dB).
    pub default_boost_db: u8,
    /// True when hardware speaker headroom is tunable (single-stage codecs without `Line Out`).
    pub has_headroom: bool,
    /// Lowest selectable headroom (dB below `0 dBFS`, i.e. loudest allowed speaker ceiling).
    pub min_headroom_db: u8,
    /// Recommended safe minimum headroom (dB below `0 dBFS`); smaller headroom warns.
    pub stock_min_headroom_db: u8,
    /// Board default headroom (dB below `0 dBFS`).
    pub default_headroom_db: u8,
    /// True when driving a direct speaker where lowering headroom below `stock_min_headroom_db` warns.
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

    /// Returns the slice of selectable headroom steps (dB below `0 dBFS`) down
    /// to `min_headroom_db` (ordered quietest to loudest).
    pub fn headroom_steps(&self) -> &'static [u8] {
        let count = HEADROOM_STEPS_DB
            .iter()
            .take_while(|&&h| h >= self.min_headroom_db)
            .count();
        &HEADROOM_STEPS_DB[..count.max(1)]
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
            .max(self.caps.min_headroom_db)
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
        self.caps.has_boost && self.effective_boost_db() > self.caps.stock_max_boost_db
    }

    pub fn line_out_is_warn(&self) -> bool {
        self.caps
            .line_out
            .as_ref()
            .is_some_and(|lo| self.effective_line_out().is_some_and(|v| v > lo.stock_max))
    }

    pub fn headroom_is_warn(&self) -> bool {
        self.caps.has_headroom && self.effective_headroom_db() < self.caps.stock_min_headroom_db
    }

    pub fn any_warn(&self) -> bool {
        self.boost_is_warn() || self.line_out_is_warn() || self.headroom_is_warn()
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
        let steps = self.caps.headroom_steps();
        if steps.len() < 2 {
            return None;
        }
        let cur = self.effective_headroom_db();
        let idx = steps.iter().position(|&v| v == cur).unwrap_or(0) as i32;
        let len = steps.len() as i32;
        let next_idx = if wrap {
            (idx + delta).rem_euclid(len) as usize
        } else {
            (idx + delta).clamp(0, len - 1) as usize
        };
        if next_idx as i32 == idx {
            return None;
        }
        let mut next = self.tuning;
        let val = steps[next_idx];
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
        next.line_out_level = (lo.board_default != Some(next_val)).then_some(next_val);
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

/// Snaps `headroom_db` (positive attenuation below `0 dBFS`) to the nearest
/// allowed step in `HEADROOM_STEPS_DB` not lower than `min_headroom_db`.
pub fn snap_headroom_db_for(headroom_db: f32, min_headroom_db: u8) -> u8 {
    let floor = f32::from(min_headroom_db.min(10));
    let clamped = if headroom_db.is_finite() {
        headroom_db.clamp(floor, 10.0)
    } else {
        floor
    };
    HEADROOM_STEPS_DB
        .iter()
        .copied()
        .filter(|&h| h >= min_headroom_db)
        .min_by(|&a, &b| {
            let da = (f32::from(a) - clamped).abs();
            let db_ = (f32::from(b) - clamped).abs();
            da.total_cmp(&db_)
        })
        .unwrap_or(HEADROOM_STEPS_DB[0])
}

/// Snaps `headroom_db` (positive attenuation below `0 dBFS`) to the nearest step in `HEADROOM_STEPS_DB`.
pub fn snap_headroom_db(headroom_db: f32) -> u8 {
    snap_headroom_db_for(headroom_db, 0)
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
            let snapped = snap_headroom_db_for(f32::from(v), caps.min_headroom_db);
            (snapped != caps.default_headroom_db).then_some(snapped)
        })
    } else {
        None
    };
    let line_out_level = caps.line_out.as_ref().and_then(|lo| {
        raw.line_out_level.and_then(|v| {
            let clamped = v.clamp(lo.min, lo.max);
            (lo.board_default != Some(clamped)).then_some(clamped)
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
    gizlet_base::write_atomic(&path, &bytes)?;
    Ok(normalized)
}

/// Deletes `audio-tuning.json` if present and fsyncs its parent directory.
pub fn remove(prefix: &Path) -> io::Result<()> {
    let path = audio_tuning_path(prefix);
    match fs::remove_file(&path) {
        Ok(()) => gizlet_base::sync_parent_dir(&path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Infers [`AudioTuningCaps`] from a parsed onboard ALSA mixer snapshot,
/// PipeWire boost plugin availability/ceiling, optional per-board
/// `/proc/device-tree/gizlet-audio` configuration, and an optional captured
/// pre-override `Line Out` baseline for unconfigured boards.
pub fn caps_from_mixer_with_board_and_baseline(
    mixer: &crate::mixer::MixerState,
    has_boost: bool,
    probed_boost_max_db: f32,
    line_out_db_bounds: Option<(f32, f32)>,
    board: Option<&BoardAudioConfig>,
    line_out_baseline: Option<u8>,
) -> AudioTuningCaps {
    let board_omits_line_out = board.is_some_and(|b| !b.declares_line_out());
    let line_out = if board_omits_line_out {
        None
    } else {
        mixer.line_out.as_ref().and_then(|v| {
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
            let baseline_or_live = line_out_baseline.map(i64::from).or(Some(v.value));
            LineOutCaps::from_hw_with_board(v.min, v.max, bounds, baseline_or_live, board)
        })
    };
    let has_internal_speakers = mixer.internal_speakers.is_some();
    let has_playback_mux = mixer.playback_mux.is_some();
    let heuristic_direct = has_playback_mux && !has_internal_speakers && line_out.is_none();
    let has_headroom = line_out.is_none()
        && mixer
            .master
            .as_ref()
            .and_then(|m| m.db)
            .is_some();
    let min_headroom_db = if has_headroom {
        board
            .and_then(|b| b.speaker_headroom_min_db)
            .map_or(0, |v| snap_headroom_db(f32::from(v)))
    } else {
        0
    };
    let default_headroom_db = if has_headroom {
        let wanted = board.and_then(|b| b.speaker_headroom_default_db).unwrap_or(
            if heuristic_direct {
                DEFAULT_DIRECT_SPK_HEADROOM_DB
            } else {
                DEFAULT_CLEAN_HEADROOM_DB
            },
        );
        snap_headroom_db_for(f32::from(wanted), min_headroom_db)
    } else {
        DEFAULT_CLEAN_HEADROOM_DB
    };
    let stock_min_headroom_db = if has_headroom {
        let wanted = board.and_then(|b| b.speaker_headroom_stock_min_db).unwrap_or(
            if heuristic_direct {
                DEFAULT_DIRECT_SPK_HEADROOM_DB
            } else {
                min_headroom_db
            },
        );
        snap_headroom_db_for(f32::from(wanted), min_headroom_db).min(default_headroom_db)
    } else {
        0
    };
    let is_direct_speaker = has_headroom && stock_min_headroom_db > min_headroom_db;
    let max_boost_db = if has_boost {
        let plugin_cap = AudioTuningCaps::max_boost_step_for(probed_boost_max_db);
        match board.and_then(|b| b.speaker_boost_max_db) {
            Some(board_cap) => AudioTuningCaps::max_boost_step_for(f32::from(board_cap)).min(plugin_cap),
            None => plugin_cap,
        }
    } else {
        0
    };
    let default_boost_db = if has_boost {
        let wanted = board
            .and_then(|b| b.speaker_boost_default_db)
            .unwrap_or(DEFAULT_BOOST_DB);
        snap_boost_db(f32::from(wanted), max_boost_db)
    } else {
        0
    };
    let stock_max_boost_db = if has_boost {
        let wanted = board
            .and_then(|b| b.speaker_boost_stock_max_db)
            .unwrap_or(STOCK_MAX_BOOST_DB);
        snap_boost_db(f32::from(wanted), max_boost_db).max(default_boost_db)
    } else {
        0
    };
    AudioTuningCaps {
        has_boost,
        max_boost_db,
        stock_max_boost_db,
        default_boost_db,
        has_headroom,
        min_headroom_db,
        stock_min_headroom_db,
        default_headroom_db,
        is_direct_speaker,
        line_out,
    }
}

/// Infers [`AudioTuningCaps`] from a parsed onboard ALSA mixer snapshot,
/// PipeWire boost plugin availability/ceiling, and optional per-board
/// `/proc/device-tree/gizlet-audio` configuration.
pub fn caps_from_mixer_with_board(
    mixer: &crate::mixer::MixerState,
    has_boost: bool,
    probed_boost_max_db: f32,
    line_out_db_bounds: Option<(f32, f32)>,
    board: Option<&BoardAudioConfig>,
) -> AudioTuningCaps {
    caps_from_mixer_with_board_and_baseline(
        mixer,
        has_boost,
        probed_boost_max_db,
        line_out_db_bounds,
        board,
        None,
    )
}

/// Infers [`AudioTuningCaps`] from a parsed onboard ALSA mixer snapshot and
/// PipeWire boost plugin availability/ceiling (no board DT declaration).
pub fn caps_from_mixer(
    mixer: &crate::mixer::MixerState,
    has_boost: bool,
    probed_boost_max_db: f32,
    line_out_db_bounds: Option<(f32, f32)>,
) -> AudioTuningCaps {
    caps_from_mixer_with_board(mixer, has_boost, probed_boost_max_db, line_out_db_bounds, None)
}

/// Reads a previously captured boot-scoped `Line Out` baseline level from `path`.
pub fn read_line_out_baseline(path: &Path) -> Option<u8> {
    fs::read_to_string(path).ok()?.trim().parse::<u8>().ok()
}

/// Captures an unconfigured board's live `Line Out` hardware level into `path`
/// once per boot (without overwriting an existing baseline) so clearing a user
/// override later restores Debian's pre-override level.
pub fn capture_line_out_baseline(path: &Path, level: u8) -> u8 {
    use std::io::Write;
    if let Some(existing) = read_line_out_baseline(path) {
        return existing;
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    match fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut f) => {
            if f.write_all(format!("{level}\n").as_bytes()).is_err() {
                let _ = fs::remove_file(path);
            }
            level
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            read_line_out_baseline(path).unwrap_or(level)
        }
        Err(_) => level,
    }
}

/// Reads the boot-scoped unconfigured-board `Line Out` baseline from [`LINE_OUT_BASELINE_PATH`].
#[cfg(target_os = "linux")]
pub fn read_default_line_out_baseline() -> Option<u8> {
    read_line_out_baseline(Path::new(LINE_OUT_BASELINE_PATH))
}

/// Probes onboard ALSA mixer, `/proc/device-tree/gizlet-audio`, and PipeWire
/// boost plugin, then loads persisted user tuning.
#[cfg(target_os = "linux")]
pub fn detect_on_device(prefix: &Path) -> Option<AudioTuningState> {
    use crate::mixer::{read_mixer, run_amixer};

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
    let board = BoardAudioConfig::current();
    let line_out_baseline = if board.as_ref().and_then(|b| b.line_out_default).is_none() {
        read_default_line_out_baseline()
    } else {
        None
    };
    let caps = caps_from_mixer_with_board_and_baseline(
        &mixer,
        has_boost,
        probed_max,
        line_out_db_bounds,
        board.as_ref(),
        line_out_baseline,
    );
    if !caps.has_any() {
        return None;
    }
    let raw = AudioTuning::load(prefix);
    Some(AudioTuningState::new(caps, raw))
}

/// Computes the target raw `Line Out` step for `apply_onboard_line_out`, or
/// `None` when an unconfigured board has neither a user override nor a
/// captured pre-override baseline (preserving Debian's ALSA default).
pub fn target_line_out_level(
    caps: &LineOutCaps,
    tuning: AudioTuning,
    headphones: bool,
    baseline: Option<u8>,
) -> Option<u8> {
    let hw_min = caps.hw_min.clamp(0, i64::from(u8::MAX)) as u8;
    let hw_max = caps.hw_max.clamp(0, i64::from(u8::MAX)) as u8;
    if headphones {
        return match (tuning.line_out_level, caps.board_default) {
            (Some(_), _) | (_, Some(_)) => Some(caps.headphone_level),
            (None, None) => baseline.map(|b| b.clamp(hw_min, hw_max)),
        };
    }
    match (tuning.line_out_level, caps.board_default) {
        (Some(v), _) => Some(v.clamp(caps.min, caps.max)),
        (None, Some(def)) => Some(def),
        (None, None) => baseline.map(|b| b.clamp(hw_min, hw_max)),
    }
}

/// Reconciles an onboard `Line Out` control with `tuning`, `headphones`, and
/// `baseline_path`:
/// - On unconfigured boards (`caps.board_default == None`), captures
///   `current_hw` into `baseline_path` before applying the first user override.
/// - When the override is later cleared (`tuning.line_out_level == None`),
///   restores the captured baseline via `write_hw` and removes `baseline_path`
///   only after `write_hw` succeeds.
pub fn reconcile_line_out_with_baseline<E, F>(
    caps: &LineOutCaps,
    current_hw: u8,
    tuning: AudioTuning,
    headphones: bool,
    baseline_path: &Path,
    mut write_hw: F,
) -> Result<Option<u8>, E>
where
    F: FnMut(u8) -> Result<(), E>,
{
    let unconfigured = caps.board_default.is_none();
    if unconfigured && tuning.line_out_level.is_some() {
        capture_line_out_baseline(baseline_path, current_hw);
    }
    let baseline = if unconfigured {
        read_line_out_baseline(baseline_path)
    } else {
        None
    };
    let Some(target) = target_line_out_level(caps, tuning, headphones, baseline) else {
        return Ok(None);
    };
    if current_hw != target {
        write_hw(target)?;
    }
    if unconfigured && tuning.line_out_level.is_none() && baseline.is_some() {
        let _ = fs::remove_file(baseline_path);
    }
    Ok(Some(target))
}

/// Applies the board's `Line Out` raw level (if present) for the active output:
/// `tuning.line_out_level` (or board `line-out-default`) on speakers, and
/// `line-out-headphone` (`0 dB`) whenever headphones are inserted so shared
/// jacks (H700) stay unattenuated.
///
/// On unconfigured boards (no `/proc/device-tree/gizlet-audio`), leaves
/// Debian's ALSA default untouched until overridden, captures the pre-override
/// level in [`LINE_OUT_BASELINE_PATH`] on first override, and restores it when
/// the override is cleared.
///
/// Returns `Ok(true)` when a `Line Out` control was found, `Ok(false)` when
/// the card has no `Line Out` control.
#[cfg(target_os = "linux")]
pub fn apply_onboard_line_out(
    card: u32,
    tuning: AudioTuning,
    headphones: bool,
    board: Option<&BoardAudioConfig>,
) -> Result<bool, String> {
    use crate::mixer::{parse_amixer_scontents, run_amixer, set_mixer_volume};

    if board.is_some_and(|b| !b.declares_line_out()) {
        return Ok(false);
    }
    let Ok(raw) = run_amixer(card, &["sget", "Line Out"]) else {
        return Ok(false);
    };
    let parsed = parse_amixer_scontents(&raw);
    let Some(vol) = parsed.line_out else {
        return Ok(false);
    };
    let Some(caps) = LineOutCaps::from_hw_with_board(vol.min, vol.max, None, Some(vol.value), board)
    else {
        return Ok(false);
    };
    let current_hw = vol.value.clamp(vol.min.max(0), vol.max.min(i64::from(u8::MAX))) as u8;
    reconcile_line_out_with_baseline(
        &caps,
        current_hw,
        tuning,
        headphones,
        Path::new(LINE_OUT_BASELINE_PATH),
        |target| set_mixer_volume(card, "Line Out", i64::from(target)).map_err(|e| e.to_string()),
    )?;
    Ok(true)
}

/// Applies a board-declared separate `Headphone` analog stage default (e.g.
/// Allwinner A133 `HPOUT` = `7` / `0 dB`) when `/proc/device-tree/gizlet-audio`
/// specifies `headphone-default`.
///
/// Returns `Ok(true)` when no action is needed or the control was updated,
/// `Ok(false)` when `headphone-default` is declared but no `Headphone` control
/// is ready yet.
#[cfg(target_os = "linux")]
pub fn apply_onboard_headphone(
    card: u32,
    board: Option<&BoardAudioConfig>,
) -> Result<bool, String> {
    use crate::mixer::{parse_amixer_scontents, run_amixer, set_mixer_volume};

    let Some(wanted) = board.and_then(|b| b.headphone_default) else {
        return Ok(true);
    };
    let Ok(raw) = run_amixer(card, &["sget", "Headphone"]) else {
        return Ok(false);
    };
    let parsed = parse_amixer_scontents(&raw);
    let Some(vol) = parsed.headphone else {
        return Ok(false);
    };
    let target = i64::from(wanted).clamp(vol.min, vol.max);
    if vol.value != target {
        set_mixer_volume(card, "Headphone", target).map_err(|e| e.to_string())?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mixer::parse_amixer_scontents;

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

    fn write_be_u32(dir: &Path, name: &str, value: u32) {
        fs::write(dir.join(name), value.to_be_bytes()).unwrap();
    }

    #[test]
    fn roundtrips_json_and_removes_file_when_default() {
        let prefix = temp_prefix("roundtrip");
        let board = BoardAudioConfig {
            line_out_default: Some(31),
            ..BoardAudioConfig::default()
        };
        let caps = AudioTuningCaps {
            has_boost: true,
            max_boost_db: 12,
            stock_max_boost_db: 8,
            default_boost_db: 8,
            has_headroom: false,
            min_headroom_db: 0,
            stock_min_headroom_db: 0,
            default_headroom_db: 0,
            is_direct_speaker: false,
            line_out: LineOutCaps::from_hw_with_board(0, 31, Some((-46.5, 0.0)), Some(31), Some(&board)),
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
    fn reads_dt_audio_config_and_returns_none_when_absent() {
        let missing = temp_prefix("dt-missing").join("gizlet-audio");
        assert_eq!(read_dt_audio(&missing), None);

        let dir = temp_prefix("dt-present");
        write_be_u32(&dir, "speaker-boost-default-db", 6);
        write_be_u32(&dir, "speaker-boost-stock-max-db", 8);
        write_be_u32(&dir, "speaker-boost-max-db", 10);
        write_be_u32(&dir, "speaker-headroom-default-db", 2);
        write_be_u32(&dir, "speaker-headroom-stock-min-db", 2);
        write_be_u32(&dir, "speaker-headroom-min-db", 0);
        write_be_u32(&dir, "line-out-min", 16);
        write_be_u32(&dir, "line-out-default", 28);
        write_be_u32(&dir, "line-out-stock-max", 28);
        write_be_u32(&dir, "line-out-max", 31);
        write_be_u32(&dir, "line-out-headphone", 31);
        write_be_u32(&dir, "headphone-default", 7);

        assert_eq!(
            read_dt_audio(&dir),
            Some(BoardAudioConfig {
                speaker_boost_default_db: Some(6),
                speaker_boost_stock_max_db: Some(8),
                speaker_boost_max_db: Some(10),
                speaker_headroom_default_db: Some(2),
                speaker_headroom_stock_min_db: Some(2),
                speaker_headroom_min_db: Some(0),
                line_out_min: Some(16),
                line_out_default: Some(28),
                line_out_stock_max: Some(28),
                line_out_max: Some(31),
                line_out_headphone: Some(31),
                headphone_default: Some(7),
            })
        );
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(missing.parent().unwrap());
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
        // Unconfigured board (no /gizlet-audio): keeps Debian live level 17/31
        // untouched unless the user explicitly overrides Line Out.
        let unconfigured =
            caps_from_mixer(&parse_amixer_scontents(h700_raw), true, 8.0, Some((-46.5, 0.0)));
        assert_eq!(unconfigured.boost_steps(), &[0, 2, 4, 6, 8]);
        assert!(!unconfigured.has_headroom);
        let lo_u = unconfigured.line_out.as_ref().unwrap();
        assert_eq!((lo_u.min, lo_u.max, lo_u.board_default, lo_u.default_level), (16, 31, None, 17));
        assert_eq!(lo_u.format_level(28), "28/31 (-4.5 dB)");
        assert_eq!(lo_u.tick_labels(), vec!["16", "19", "22", "25", "28", "31"]);
        assert_eq!(target_line_out_level(lo_u, AudioTuning::default(), false, None), None);
        assert_eq!(target_line_out_level(lo_u, AudioTuning::default(), true, None), None);
        assert_eq!(target_line_out_level(lo_u, AudioTuning::default(), false, Some(17)), Some(17));
        assert_eq!(target_line_out_level(lo_u, AudioTuning::default(), true, Some(17)), Some(17));
        let user_override = AudioTuning { line_out_level: Some(28), ..AudioTuning::default() };
        assert_eq!(target_line_out_level(lo_u, user_override, false, None), Some(28));
        assert_eq!(target_line_out_level(lo_u, user_override, true, None), Some(31));
        assert_eq!(target_line_out_level(lo_u, user_override, false, Some(17)), Some(28));
        assert_eq!(target_line_out_level(lo_u, user_override, true, Some(17)), Some(31));
        // Even if hardware now reads 28 after reboot, unconfigured board keeps the user override.
        let st_unconf = AudioTuningState::new(unconfigured.clone(), user_override);
        assert_eq!(st_unconf.tuning.line_out_level, Some(28));
        assert!(!st_unconf.is_default());

        // End-to-end unconfigured board override -> headphone -> failed reset -> reset restores 17.
        let base_dir = temp_prefix("line-out-baseline");
        let baseline_path = base_dir.join("audio-line-out-baseline");
        let mut hw: u8 = 17;
        // Before any override, speakers and headphones leave Debian's 17 untouched.
        assert_eq!(
            reconcile_line_out_with_baseline(lo_u, hw, AudioTuning::default(), false, &baseline_path, |v| -> Result<(), ()> {
                hw = v;
                Ok(())
            })
            .unwrap(),
            None
        );
        assert_eq!(hw, 17);
        assert!(!baseline_path.exists());
        // User overrides Line Out to 28: captures baseline 17 first, writes 28.
        assert_eq!(
            reconcile_line_out_with_baseline(lo_u, hw, user_override, false, &baseline_path, |v| -> Result<(), ()> {
                hw = v;
                Ok(())
            })
            .unwrap(),
            Some(28)
        );
        assert_eq!(hw, 28);
        assert_eq!(read_line_out_baseline(&baseline_path), Some(17));
        // Re-detecting caps with the captured baseline keeps default_level at 17 even while hw == 28.
        let h700_overridden = h700_raw.replace("Playback 17 [55%] [-21.00dB]", "Playback 28 [90%] [-4.50dB]");
        let redetected = caps_from_mixer_with_board_and_baseline(
            &parse_amixer_scontents(&h700_overridden),
            true,
            8.0,
            Some((-46.5, 0.0)),
            None,
            read_line_out_baseline(&baseline_path),
        );
        assert_eq!(redetected.line_out.as_ref().unwrap().default_level, 17);
        // Plugging in headphones raises Line Out to 31 without clobbering baseline 17.
        assert_eq!(
            reconcile_line_out_with_baseline(lo_u, hw, user_override, true, &baseline_path, |v| -> Result<(), ()> {
                hw = v;
                Ok(())
            })
            .unwrap(),
            Some(31)
        );
        assert_eq!(hw, 31);
        assert_eq!(read_line_out_baseline(&baseline_path), Some(17));
        // If ALSA write fails on reset, baseline stays preserved for retry.
        assert!(
            reconcile_line_out_with_baseline(lo_u, hw, AudioTuning::default(), false, &baseline_path, |_| -> Result<(), &'static str> {
                Err("transient mixer error")
            })
            .is_err()
        );
        assert_eq!(read_line_out_baseline(&baseline_path), Some(17));
        // Successful Restore Default Audio writes baseline 17 back to hardware and clears baseline file.
        assert_eq!(
            reconcile_line_out_with_baseline(lo_u, hw, AudioTuning::default(), false, &baseline_path, |v| -> Result<(), ()> {
                hw = v;
                Ok(())
            })
            .unwrap(),
            Some(17)
        );
        assert_eq!(hw, 17);
        assert!(!baseline_path.exists());
        // After reset completes, subsequent calls with no override leave ALSA untouched again.
        assert_eq!(
            reconcile_line_out_with_baseline(lo_u, hw, AudioTuning::default(), true, &baseline_path, |v| -> Result<(), ()> {
                hw = v;
                Ok(())
            })
            .unwrap(),
            None
        );
        assert_eq!(hw, 17);
        let _ = fs::remove_dir_all(&base_dir);

        // Configured RG40XX-H board (/gizlet-audio): default 28, stock_max 28, max 31.
        let rg40xx_board = BoardAudioConfig {
            line_out_min: Some(16),
            line_out_default: Some(28),
            line_out_stock_max: Some(28),
            line_out_max: Some(31),
            line_out_headphone: Some(31),
            speaker_boost_default_db: Some(8),
            speaker_boost_stock_max_db: Some(8),
            speaker_boost_max_db: Some(12),
            ..BoardAudioConfig::default()
        };
        let rg40xx = caps_from_mixer_with_board(
            &parse_amixer_scontents(h700_raw),
            true,
            12.0,
            Some((-46.5, 0.0)),
            Some(&rg40xx_board),
        );
        let lo_rg = rg40xx.line_out.as_ref().unwrap();
        assert_eq!(
            (lo_rg.min, lo_rg.max, lo_rg.stock_max, lo_rg.board_default, lo_rg.default_level, lo_rg.headphone_level),
            (16, 31, 28, Some(28), 28, 31)
        );
        assert_eq!(target_line_out_level(lo_rg, AudioTuning::default(), false, None), Some(28));
        assert_eq!(target_line_out_level(lo_rg, AudioTuning::default(), true, None), Some(31));
        let st_rg = AudioTuningState::new(rg40xx.clone(), AudioTuning::default());
        assert_eq!(st_rg.effective_line_out(), Some(28));
        assert!(!st_rg.line_out_is_warn());
        assert!(!st_rg.any_warn());
        let stepped_up = st_rg.step_line_out(1, false).unwrap();
        assert_eq!(stepped_up.line_out_level, Some(29));
        let st_warn = AudioTuningState::new(rg40xx.clone(), stepped_up);
        assert!(st_warn.line_out_is_warn());
        assert!(st_warn.any_warn());
        // Stepping back to board default 28 clears line_out_level back to None.
        let stepped_back = st_warn.step_line_out(-1, false).unwrap();
        assert_eq!(stepped_back.line_out_level, None);

        // Board hard limits cap Line Out max, boost max, and headroom floor while preserving hw dB.
        let capped_board = BoardAudioConfig {
            line_out_min: Some(18),
            line_out_default: Some(26),
            line_out_stock_max: Some(27),
            line_out_max: Some(29),
            line_out_headphone: Some(31),
            speaker_boost_default_db: Some(4),
            speaker_boost_stock_max_db: Some(4),
            speaker_boost_max_db: Some(6),
            ..BoardAudioConfig::default()
        };
        let capped = caps_from_mixer_with_board(
            &parse_amixer_scontents(h700_raw),
            true,
            12.0,
            Some((-46.5, 0.0)),
            Some(&capped_board),
        );
        assert_eq!(capped.boost_steps(), &[0, 2, 4, 6]);
        assert_eq!((capped.default_boost_db, capped.stock_max_boost_db, capped.max_boost_db), (4, 4, 6));
        let lo_cap = capped.line_out.as_ref().unwrap();
        assert_eq!((lo_cap.min, lo_cap.max, lo_cap.hw_max, lo_cap.headphone_level), (18, 29, 31, 31));
        assert_eq!(lo_cap.format_level(28), "28/31 (-4.5 dB)");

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
        assert_eq!(v30.default_boost_db, 4);
        assert_eq!(v30.stock_max_boost_db, 6);
        assert!(v30.has_headroom);
        assert!(v30.is_direct_speaker);
        assert_eq!(v30.default_headroom_db, 4);
        assert_eq!(v30.stock_min_headroom_db, 4);
        assert_eq!(v30.min_headroom_db, 0);
        assert!(v30.line_out.is_none());

        let state = AudioTuningState::new(v30, AudioTuning::default());
        assert!(!state.any_warn());
        let oc_hr = state.step_headroom(1, false).unwrap();
        let st_hr = AudioTuningState::new(state.caps.clone(), oc_hr);
        assert_eq!(st_hr.effective_headroom_db(), 2);
        assert!(st_hr.headroom_is_warn());

        // Board declaring /gizlet-audio WITHOUT line-out-* (e.g. TrimUI Brick Pro A133
        // routed through HPOUT) must hide the unwired Line Out slider cleanly.
        let brick_pro_board = BoardAudioConfig {
            headphone_default: Some(7),
            speaker_boost_default_db: Some(4),
            speaker_boost_stock_max_db: Some(6),
            speaker_boost_max_db: Some(12),
            ..BoardAudioConfig::default()
        };
        let brick_pro = caps_from_mixer_with_board(
            &parse_amixer_scontents(h700_raw),
            true,
            12.0,
            Some((-46.5, 0.0)),
            Some(&brick_pro_board),
        );
        assert!(brick_pro.line_out.is_none());
        assert!(!brick_pro.has_headroom);
        assert_eq!(
            (brick_pro.default_boost_db, brick_pro.stock_max_boost_db, brick_pro.max_boost_db),
            (4, 6, 12)
        );

        // Board-declared headroom hard floor blocks 0 dB completely.
        let hr_board = BoardAudioConfig {
            speaker_headroom_default_db: Some(4),
            speaker_headroom_stock_min_db: Some(4),
            speaker_headroom_min_db: Some(2),
            ..BoardAudioConfig::default()
        };
        let hr_capped = caps_from_mixer_with_board(&parse_amixer_scontents(v30_raw), true, 12.0, None, Some(&hr_board));
        assert_eq!(hr_capped.headroom_steps(), &[10, 6, 4, 2]);
        let st_hrc = AudioTuningState::new(hr_capped, AudioTuning { speaker_headroom_db: Some(0), ..AudioTuning::default() });
        assert_eq!(st_hrc.effective_headroom_db(), 2);
        assert!(st_hrc.headroom_is_warn());
    }
}
